package main

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/grafana/grafana-plugin-sdk-go/backend"
)

const accountDir = "/var/run/secrets/kubernetes.io/serviceaccount/"

type cluster struct {
	name   string
	url    string
	client *http.Client
	token  func() (string, error)
}

// settings are those of the app in Grafana. Its secure settings have the token of each cluster, as
// `token.<name>`.
type settings struct {
	Clusters []struct {
		Name string `json:"name"`
		URL  string `json:"url"`
		// The certificates that the API server is trusted by, or the usual ones.
		CA string `json:"ca"`
		// Read for each request instead of the secure setting, so that something can replace it.
		TokenFile string `json:"tokenFile"`
	} `json:"clusters"`
}

// clustersOf are the clusters of the settings, or the one that Grafana runs in if they name none.
func clustersOf(app backend.AppInstanceSettings) ([]*cluster, error) {
	var set settings
	if len(app.JSONData) > 0 {
		if err := json.Unmarshal(app.JSONData, &set); err != nil {
			return nil, err
		}
	}
	if len(set.Clusters) == 0 {
		ca, err := os.ReadFile(accountDir + "ca.crt")
		if err != nil {
			return nil, fmt.Errorf("the settings name no cluster, and Grafana has no service account in one: %w", err)
		}
		// Grafana doesn't pass its environment on, so KUBERNETES_SERVICE_HOST is not there.
		here, err := newCluster("local", "https://kubernetes.default.svc", string(ca), tokenIn(accountDir+"token"))
		return []*cluster{here}, err
	}
	var clusters []*cluster
	for _, wanted := range set.Clusters {
		if !isName(wanted.Name) {
			return nil, fmt.Errorf("the cluster name %q may only have small letters, digits, dots and hyphens", wanted.Name)
		}
		if slices.ContainsFunc(clusters, func(c *cluster) bool { return c.name == wanted.Name }) {
			return nil, fmt.Errorf("two clusters are named %s", wanted.Name)
		}
		// The token must not travel in the open.
		if address, err := url.Parse(wanted.URL); err != nil || address.Scheme != "https" || address.Host == "" {
			return nil, fmt.Errorf("the url of the cluster %s must start with https://", wanted.Name)
		}
		token := tokenIn(wanted.TokenFile)
		if wanted.TokenFile == "" {
			secret := strings.TrimSpace(app.DecryptedSecureJSONData["token."+wanted.Name])
			if secret == "" {
				return nil, fmt.Errorf("the cluster %s has neither a tokenFile nor the secure setting token.%s", wanted.Name, wanted.Name)
			}
			token = func() (string, error) { return secret, nil }
		}
		made, err := newCluster(wanted.Name, wanted.URL, wanted.CA, token)
		if err != nil {
			return nil, err
		}
		clusters = append(clusters, made)
	}
	return clusters, nil
}

func tokenIn(file string) func() (string, error) {
	return func() (string, error) {
		token, err := os.ReadFile(file)
		return strings.TrimSpace(string(token)), err
	}
}

func newCluster(name, address, ca string, token func() (string, error)) (*cluster, error) {
	transport := http.DefaultTransport.(*http.Transport).Clone()
	if ca != "" {
		roots := x509.NewCertPool()
		if !roots.AppendCertsFromPEM([]byte(ca)) {
			return nil, fmt.Errorf("the ca of the cluster %s is no certificate", name)
		}
		transport.TLSClientConfig = &tls.Config{RootCAs: roots}
	}
	return &cluster{
		name: name,
		url:  strings.TrimSuffix(address, "/"),
		client: &http.Client{
			// A cluster that doesn't answer must not hold up what the others say for long.
			Timeout:   5 * time.Second,
			Transport: transport,
			// The API server doesn't redirect, and nothing else should get the token.
			CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
		},
		token: token,
	}, nil
}

// refusal is what the API server said, in its own words.
type refusal struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

func (r *refusal) Error() string { return r.Message }

func isForbidden(err error) bool {
	var refused *refusal
	return errors.As(err, &refused) && refused.Code == http.StatusForbidden
}

// call asks the API server as someone, or as Grafana's own service account.
func (c *cluster) call(ctx context.Context, as *person, method, path string, body, answer any) error {
	var sent io.Reader
	if body != nil {
		encoded, err := json.Marshal(body)
		if err != nil {
			return err
		}
		sent = bytes.NewReader(encoded)
	}
	request, err := http.NewRequestWithContext(ctx, method, c.url+path, sent)
	if err != nil {
		return err
	}
	token, err := c.token()
	if err != nil {
		return err
	}
	request.Header.Set("Authorization", "Bearer "+token)
	request.Header.Set("Accept", "application/json")
	switch method {
	case http.MethodPatch:
		request.Header.Set("Content-Type", "application/merge-patch+json")
	case http.MethodPost:
		request.Header.Set("Content-Type", "application/json")
	}
	if as != nil {
		request.Header.Set("Impersonate-User", as.username)
		request.Header.Set("Impersonate-Group", as.group)
	}
	response, err := c.client.Do(request)
	if err != nil {
		return fmt.Errorf("can't reach the Kubernetes API of the cluster %s: %w", c.name, err)
	}
	defer response.Body.Close()
	if response.StatusCode >= 300 {
		refused := refusal{}
		text, _ := io.ReadAll(io.LimitReader(response.Body, 1<<20))
		if json.Unmarshal(text, &refused) != nil || refused.Message == "" {
			refused.Message = "the Kubernetes API of the cluster " + c.name + " says " + response.Status
		}
		refused.Code = response.StatusCode
		return &refused
	}
	if answer == nil {
		return nil
	}
	return json.NewDecoder(response.Body).Decode(answer)
}

func resources(namespace, kind string, rest ...string) string {
	path := "/apis/hitari.dev/v1alpha1"
	if namespace != "" {
		path += "/namespaces/" + url.PathEscape(namespace)
	}
	path += "/" + kind
	for _, part := range rest {
		path += "/" + url.PathEscape(part)
	}
	return path
}
