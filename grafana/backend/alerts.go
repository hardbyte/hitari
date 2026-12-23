package main

import (
	"cmp"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"time"
)

// notification is what a webhook contact point of Grafana's alerting sends.
type notification struct {
	Alerts []alert `json:"alerts"`
}

type alert struct {
	Status      string            `json:"status"`
	Labels      map[string]string `json:"labels"`
	Annotations map[string]string `json:"annotations"`
	StartsAt    time.Time         `json:"startsAt"`
}

// alerts sets the level for the alerts that fire. An override ends by itself, and not when the
// alert does, because what follows a problem can explain it too.
func (f fleet) alerts(as person, r *http.Request) (any, error) {
	var received notification
	if err := decode(r, &received); err != nil {
		return nil, err
	}
	spaces, problems := f.spaces(r.Context(), as)
	made := []string{}
	var errs []error
	// Grafana only shows that a contact point fails if it hears of it.
	for _, problem := range problems {
		errs = append(errs, errors.New(problem.Message))
	}
	for _, alert := range received.Alerts {
		if alert.Status != "firing" {
			continue
		}
		at, wanted, err := alert.wants(spaces)
		if err != nil {
			errs = append(errs, err)
			continue
		}
		// Grafana sends an alert again for as long as it fires. An alert that never stops must not
		// keep the level changed for ever.
		if at.hasSince(alert.StartsAt, wanted) {
			continue
		}
		c, err := f.named(at.Cluster)
		if err != nil {
			return nil, err
		}
		name, err := c.create(r.Context(), as, at.Name, wanted)
		if err != nil {
			errs = append(errs, err)
			continue
		}
		at.Overrides = append(at.Overrides, shownOverride{Name: name, Created: time.Now(), Spec: wanted, Mine: true})
		made = append(made, name)
	}
	return map[string]any{"made": made}, errors.Join(errs...)
}

// wants says which level to set for an alert, and where.
func (a alert) wants(spaces []*space) (*space, spec, error) {
	name := a.Labels["alertname"]
	refuse := func(why string) (*space, spec, error) {
		return nil, spec{}, &refusal{http.StatusBadRequest, fmt.Sprintf("the alert %q %s", name, why)}
	}
	wanted := spec{
		Service:  cmp.Or(a.Labels["service_name"], a.Labels["service"]),
		Logs:     a.Annotations["hitari_logs"],
		Traces:   a.Annotations["hitari_traces"],
		When:     a.Annotations["hitari_when"],
		Duration: a.Annotations["hitari_for"],
		Reason:   fmt.Sprintf("The alert %s fires", name),
	}
	if wanted.Logs == "" && wanted.Traces == "" {
		wanted.Logs = "debug"
	}
	if wanted.Service == "" {
		return refuse("has no label service_name")
	}
	cluster := cmp.Or(a.Labels["k8s_cluster_name"], a.Labels["cluster"])
	namespace := cmp.Or(a.Labels["k8s_namespace_name"], a.Labels["namespace"])
	var found *space
	for _, space := range spaces {
		if namespace != "" && space.Name != namespace || cluster != "" && space.Cluster != cluster {
			continue
		}
		policy, runs := space.policyFor(wanted.Service)
		if !runs {
			continue
		}
		if found != nil {
			return refuse("needs the labels namespace and cluster, because " + wanted.Service + " runs in several places")
		}
		found = space
		wanted.PolicyRef.Name = policy
	}
	if found == nil {
		return refuse("is about " + wanted.Service + ", which no policy here allows, or which isn't running")
	}
	return found, wanted, nil
}

// policyFor is the policy that allows to set the level of a running service: the default one, or the first.
func (s *space) policyFor(service string) (string, bool) {
	var first string
	for _, policy := range s.Policies {
		if !slices.ContainsFunc(policy.Services, func(running runningService) bool { return running.Name == service }) {
			continue
		}
		if policy.Name == "default" {
			return policy.Name, true
		}
		first = cmp.Or(first, policy.Name)
	}
	return first, first != ""
}

// hasSince says whether the same was asked since a time, even if it is over by now.
func (s *space) hasSince(start time.Time, wanted spec) bool {
	return slices.ContainsFunc(s.Overrides, func(o shownOverride) bool {
		// Kubernetes only keeps whole seconds.
		return o.Mine && !o.Created.Before(start.Truncate(time.Second)) &&
			o.Spec.Service == wanted.Service && o.Spec.Logs == wanted.Logs && o.Spec.Traces == wanted.Traces &&
			o.Spec.When == wanted.When && o.Spec.Reason == wanted.Reason
	})
}
