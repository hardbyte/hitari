package main

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"regexp"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/grafana/grafana-plugin-sdk-go/backend/log"
	"github.com/grafana/grafana-plugin-sdk-go/backend/resource/httpadapter"
)

type metadata struct {
	Name         string    `json:"name,omitempty"`
	GenerateName string    `json:"generateName,omitempty"`
	Namespace    string    `json:"namespace,omitempty"`
	Created      time.Time `json:"creationTimestamp,omitzero"`
}

type policy struct {
	Metadata metadata        `json:"metadata"`
	Spec     json.RawMessage `json:"spec"`
	Status   struct {
		Services []runningService `json:"services"`
	} `json:"status"`
}

type runningService struct {
	Name      string `json:"name"`
	Instances int    `json:"instances"`
	// Its levels without overrides.
	Usual string `json:"usual,omitempty"`
}

type override struct {
	APIVersion string          `json:"apiVersion"`
	Kind       string          `json:"kind"`
	Metadata   metadata        `json:"metadata"`
	Spec       spec            `json:"spec"`
	Status     json.RawMessage `json:"status,omitempty"`
}

type spec struct {
	PolicyRef struct {
		Name string `json:"name"`
	} `json:"policyRef"`
	RequestedBy string `json:"requestedBy"`
	Reason      string `json:"reason,omitempty"`
	Service     string `json:"service"`
	Level       string `json:"level"`
	When        string `json:"when,omitempty"`
	Duration    string `json:"duration,omitempty"`
}

type list[T any] struct {
	Items []T `json:"items"`
}

type shownPolicy struct {
	Name     string           `json:"name"`
	Spec     json.RawMessage  `json:"spec"`
	Services []runningService `json:"services"`
}

type shownOverride struct {
	Name    string          `json:"name"`
	Created time.Time       `json:"created"`
	Spec    spec            `json:"spec"`
	Status  json.RawMessage `json:"status,omitempty"`
	By      string          `json:"by"`
	Mine    bool            `json:"mine"`
}

type space struct {
	Cluster string `json:"cluster"`
	Name    string `json:"name"`
	// Null for who may not set a level there.
	Policies  []shownPolicy   `json:"policies"`
	Overrides []shownOverride `json:"overrides"`
}

// The names of Kubernetes. Nothing else may become a part of a path.
var isName = regexp.MustCompile(`^[a-z0-9]([a-z0-9.-]{0,251}[a-z0-9])?$`).MatchString

type handler func(as person, r *http.Request) (any, error)

func routes(clusters fleet) http.Handler {
	mux := http.NewServeMux()
	handle := func(pattern string, do handler) {
		mux.HandleFunc(pattern, func(w http.ResponseWriter, r *http.Request) {
			as, err := personOf(httpadapter.UserFromContext(r.Context()))
			if err != nil {
				answer(w, http.StatusForbidden, map[string]string{"message": err.Error()})
				return
			}
			for _, part := range []string{"cluster", "namespace", "name"} {
				if value := r.PathValue(part); value != "" && !isName(value) {
					answer(w, http.StatusBadRequest, map[string]string{"message": value + " is not a name"})
					return
				}
			}
			r.Body = http.MaxBytesReader(w, r.Body, 64<<10)
			result, err := do(as, r)
			if err != nil {
				code := http.StatusBadGateway
				var refused *refusal
				if errors.As(err, &refused) {
					code = refused.Code
				}
				log.DefaultLogger.Warn("Refused", "as", as.username, "path", r.URL.Path, "error", err)
				answer(w, code, map[string]string{"message": err.Error()})
				return
			}
			answer(w, http.StatusOK, result)
		})
	}
	in := func(do func(*cluster, person, *http.Request) (any, error)) handler {
		return func(as person, r *http.Request) (any, error) {
			c, err := clusters.named(r.PathValue("cluster"))
			if err != nil {
				return nil, err
			}
			return do(c, as, r)
		}
	}
	handle("GET /state", clusters.state)
	handle("POST /alerts", clusters.alerts)
	handle("POST /{cluster}/{namespace}/overrides", in((*cluster).set))
	handle("DELETE /{cluster}/{namespace}/overrides/{name}", in((*cluster).end))
	handle("POST /{cluster}/{namespace}/overrides/{name}/decision", in((*cluster).decide))
	return mux
}

func answer(w http.ResponseWriter, code int, body any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	if err := json.NewEncoder(w).Encode(body); err != nil {
		log.DefaultLogger.Warn("Can't answer", "error", err)
	}
}

// fleet is all the clusters that Grafana knows.
type fleet []*cluster

func (f fleet) named(name string) (*cluster, error) {
	for _, c := range f {
		if c.name == name {
			return c, nil
		}
	}
	return nil, &refusal{http.StatusNotFound, "Grafana knows no cluster " + name}
}

type problem struct {
	Cluster string `json:"cluster"`
	Message string `json:"message"`
}

// spaces also has what went wrong, as the other clusters still count when one can't be reached.
func (f fleet) spaces(ctx context.Context, as person) ([]*space, []problem) {
	found := make([][]*space, len(f))
	errs := make([]error, len(f))
	var group sync.WaitGroup
	for i, c := range f {
		group.Go(func() { found[i], errs[i] = c.spaces(ctx, as) })
	}
	group.Wait()
	spaces, problems := []*space{}, []problem{}
	for i, c := range f {
		spaces = append(spaces, found[i]...)
		if errs[i] != nil {
			log.DefaultLogger.Warn("Can't read a cluster", "cluster", c.name, "error", errs[i])
			problems = append(problems, problem{c.name, errs[i].Error()})
		}
	}
	return spaces, problems
}

// state is what a person may see, in all namespaces that have a policy.
func (f fleet) state(as person, r *http.Request) (any, error) {
	spaces, problems := f.spaces(r.Context(), as)
	return map[string]any{"namespaces": spaces, "problems": problems}, nil
}

func (c *cluster) spaces(ctx context.Context, as person) ([]*space, error) {
	var all list[policy]
	// People may not list the policies of the whole cluster, so Grafana finds the namespaces.
	if err := c.call(ctx, nil, "GET", resources("", "telemetryoverridepolicies"), nil, &all); err != nil {
		return nil, err
	}
	var names []string
	for _, policy := range all.Items {
		names = append(names, policy.Metadata.Namespace)
	}
	slices.Sort(names)
	names = slices.Compact(names)

	spaces := make([]*space, len(names))
	errs := make([]error, len(names))
	var group sync.WaitGroup
	for i, name := range names {
		group.Go(func() { spaces[i], errs[i] = c.space(ctx, as, name) })
	}
	group.Wait()
	if err := errors.Join(errs...); err != nil {
		return nil, err
	}
	return slices.DeleteFunc(spaces, func(s *space) bool { return s == nil }), nil
}

// space is nil for who may not see which levels are changed there.
func (c *cluster) space(ctx context.Context, as person, name string) (*space, error) {
	var overrides list[override]
	err := c.call(ctx, &as, "GET", resources(name, "telemetryoverrides"), nil, &overrides)
	if isForbidden(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	found := space{Cluster: c.name, Name: name, Overrides: []shownOverride{}}
	for _, o := range overrides.Items {
		found.Overrides = append(found.Overrides, shownOverride{
			Name: o.Metadata.Name, Created: o.Metadata.Created, Spec: o.Spec, Status: o.Status,
			By: shown(o.Spec.RequestedBy), Mine: o.Spec.RequestedBy == as.username,
		})
	}
	var policies list[policy]
	err = c.call(ctx, &as, "GET", resources(name, "telemetryoverridepolicies"), nil, &policies)
	if isForbidden(err) {
		return &found, nil
	}
	if err != nil {
		return nil, err
	}
	found.Policies = []shownPolicy{}
	for _, p := range policies.Items {
		services := p.Status.Services
		if services == nil {
			services = []runningService{}
		}
		found.Policies = append(found.Policies, shownPolicy{p.Metadata.Name, p.Spec, services})
	}
	return &found, nil
}

func decode(r *http.Request, into any) error {
	if err := json.NewDecoder(r.Body).Decode(into); err != nil {
		return &refusal{http.StatusBadRequest, "can't read the request: " + err.Error()}
	}
	return nil
}

func (c *cluster) set(as person, r *http.Request) (any, error) {
	namespace := r.PathValue("namespace")
	var wanted spec
	if err := decode(r, &wanted); err != nil {
		return nil, err
	}
	name, err := c.create(r.Context(), as, namespace, wanted)
	if err != nil {
		return nil, err
	}
	return map[string]string{"name": name}, nil
}

func (c *cluster) create(ctx context.Context, as person, namespace string, wanted spec) (string, error) {
	wanted.RequestedBy = as.username
	change := override{APIVersion: "hitari.dev/v1alpha1", Kind: "TelemetryOverride", Spec: wanted}
	change.Metadata.GenerateName = prefix(wanted.Service)
	var made override
	// Otherwise an older definition would drop a condition that it doesn't know, and allow the rest.
	path := resources(namespace, "telemetryoverrides") + "?fieldValidation=Strict"
	if err := c.call(ctx, &as, "POST", path, change, &made); err != nil {
		return "", err
	}
	log.DefaultLogger.Info("Set a level", "as", as.username, "cluster", c.name, "namespace", namespace, "name", made.Metadata.Name)
	return made.Metadata.Name, nil
}

// prefix is the start of a name, of which the API server makes the rest.
func prefix(service string) string {
	name := strings.Map(func(c rune) rune {
		if c >= 'a' && c <= 'z' || c >= '0' && c <= '9' {
			return c
		}
		return '-'
	}, strings.ToLower(service))
	name = strings.Trim(name[:min(len(name), 50)], "-")
	if name == "" {
		name = "override"
	}
	return name + "-"
}

func (c *cluster) end(as person, r *http.Request) (any, error) {
	path := resources(r.PathValue("namespace"), "telemetryoverrides", r.PathValue("name"))
	if err := c.call(r.Context(), &as, "DELETE", path, nil, nil); err != nil {
		return nil, err
	}
	log.DefaultLogger.Info("Ended", "as", as.username, "cluster", c.name, "path", path)
	return map[string]string{}, nil
}

func (c *cluster) decide(as person, r *http.Request) (any, error) {
	var decision struct {
		Approved bool   `json:"approved"`
		By       string `json:"by"`
		Reason   string `json:"reason"`
	}
	if err := decode(r, &decision); err != nil {
		return nil, err
	}
	decision.By = as.username
	path := resources(r.PathValue("namespace"), "telemetryoverrides", r.PathValue("name"), "status")
	patch := map[string]any{"status": map[string]any{"decision": decision}}
	if err := c.call(r.Context(), &as, "PATCH", path, patch, nil); err != nil {
		return nil, err
	}
	log.DefaultLogger.Info("Decided", "as", as.username, "cluster", c.name, "path", path, "approved", decision.Approved)
	return map[string]string{}, nil
}
