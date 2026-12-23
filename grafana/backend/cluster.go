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
	"strings"
	"time"
)

const accountDir = "/var/run/secrets/kubernetes.io/serviceaccount/"

type cluster struct {
	url    string
	client *http.Client
	// Kubernetes replaces the token from time to time.
	token func() (string, error)
}

func inCluster() (*cluster, error) {
	ca, err := os.ReadFile(accountDir + "ca.crt")
	if err != nil {
		return nil, fmt.Errorf("Grafana must run in the cluster, with a service account: %w", err)
	}
	roots := x509.NewCertPool()
	if !roots.AppendCertsFromPEM(ca) {
		return nil, errors.New("the service account has no usable certificate")
	}
	// Grafana doesn't pass its environment on, so KUBERNETES_SERVICE_HOST is not there.
	return &cluster{
		url: "https://kubernetes.default.svc",
		client: &http.Client{
			Timeout:   10 * time.Second,
			Transport: &http.Transport{TLSClientConfig: &tls.Config{RootCAs: roots}},
		},
		token: func() (string, error) {
			token, err := os.ReadFile(accountDir + "token")
			return strings.TrimSpace(string(token)), err
		},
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
		return fmt.Errorf("can't reach the Kubernetes API: %w", err)
	}
	defer response.Body.Close()
	if response.StatusCode >= 300 {
		refused := refusal{}
		text, _ := io.ReadAll(io.LimitReader(response.Body, 1<<20))
		if json.Unmarshal(text, &refused) != nil || refused.Message == "" {
			refused.Message = "the Kubernetes API says " + response.Status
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
