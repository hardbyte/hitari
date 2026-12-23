package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/grafana/grafana-plugin-sdk-go/backend"
	"github.com/grafana/grafana-plugin-sdk-go/backend/resource/httpadapter"
)

func TestEachLoginHasItsOwnName(t *testing.T) {
	valid := regexp.MustCompile(`^[a-z0-9]([-a-z0-9]*[a-z0-9])?(\.[a-z0-9]([-a-z0-9]*[a-z0-9])?)*$`)
	logins := []string{
		"ana", "Ana", "ana@example.com", "ana-40example.com", "ana.example.com", "ana..b", ".ana", "ana.",
		"-ana", "x-ana", "x--2dana", "zoë", "a b", "-", "a.-b", "system:admin",
	}
	seen := map[string]string{}
	for _, login := range logins {
		name := accountName(login)
		if !valid.MatchString(name) {
			t.Errorf("%q becomes %q, which Kubernetes refuses", login, name)
		}
		if other, taken := seen[name]; taken {
			t.Errorf("%q and %q are both %q", login, other, name)
		}
		seen[name] = login
		if back := shown(peoplePrefix + name); back != login {
			t.Errorf("%q is shown as %q", login, back)
		}
	}
	if shown("ana@example.com") != "ana@example.com" {
		t.Error("someone who isn't of Grafana is shown differently")
	}
}

// ask sends a request to the plugin, and returns what the API server was asked.
func ask(t *testing.T, user *backend.User, method, path, body string) (int, []*http.Request, string) {
	t.Helper()
	var asked []*http.Request
	var sent string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked = append(asked, r)
		var into json.RawMessage
		if json.NewDecoder(r.Body).Decode(&into) == nil {
			sent = string(into)
		}
		w.Write([]byte(`{"metadata": {"name": "shop-1"}}`))
	}))
	defer server.Close()
	c := &cluster{server.URL, server.Client(), func() (string, error) { return "secret", nil }}

	var code int
	sender := backend.CallResourceResponseSenderFunc(func(r *backend.CallResourceResponse) error {
		if r.Status != 0 {
			code = r.Status
		}
		return nil
	})
	err := httpadapter.New(routes(c)).CallResource(t.Context(), &backend.CallResourceRequest{
		PluginContext: backend.PluginContext{User: user}, Method: method, Path: path, URL: path, Body: []byte(body),
	}, sender)
	if err != nil {
		t.Fatal(err)
	}
	return code, asked, sent
}

func TestAPersonAsksAsThemselves(t *testing.T) {
	user := &backend.User{Login: "ana@example.com", Role: "Editor"}
	body := `{"service": "shop", "level": "debug", "reason": "slow", "requestedBy": "ben", "policyRef": {"name": "default"}}`
	code, asked, sent := ask(t, user, "POST", "shop/overrides", body)
	if code != 200 || len(asked) != 1 {
		t.Fatalf("%d after %d requests", code, len(asked))
	}
	name := "system:serviceaccount:hitari-grafana-people:ana-40example.com"
	header := asked[0].Header
	if header.Get("Impersonate-User") != name || header.Get("Impersonate-Group") != "hitari:grafana:editor" {
		t.Errorf("asked as %v", header)
	}
	if !strings.Contains(sent, `"requestedBy":"`+name+`"`) || strings.Contains(sent, "ben") {
		t.Errorf("sent %s", sent)
	}
}

func TestNobodyElseGetsThrough(t *testing.T) {
	for _, user := range []*backend.User{nil, {Role: "Admin"}, {Login: "ana", Role: "None"}, {Login: "ana"}} {
		if code, asked, _ := ask(t, user, "GET", "state", ""); code != 403 || len(asked) != 0 {
			t.Errorf("%v: %d after %d requests", user, code, len(asked))
		}
	}
}

func TestAPathStaysWithinItsNamespace(t *testing.T) {
	user := &backend.User{Login: "ana", Role: "Admin"}
	for _, path := range []string{"shop/overrides/a%2F..%2Fb", "shop/overrides/%2e%2e", "a%2Fb/overrides/c"} {
		if code, asked, _ := ask(t, user, "DELETE", path, ""); code == 200 || len(asked) != 0 {
			t.Errorf("%s: %d after %d requests", path, code, len(asked))
		}
	}
}

func TestAFiringAlertRaisesItsServiceOnce(t *testing.T) {
	spaces := func() []*space {
		running := []runningService{{Name: "shop", Instances: 2}}
		return []*space{
			{Name: "eu", Policies: []shownPolicy{{Name: "strict", Services: running}, {Name: "default", Services: running}}},
			{Name: "us", Policies: []shownPolicy{{Name: "strict", Services: running}}},
		}
	}
	fires := alert{Status: "firing", Labels: map[string]string{"alertname": "Errors", "service_name": "shop", "namespace": "eu"},
		Annotations: map[string]string{"hitari_targets": "shop::prices, sqlx"}}
	at, wanted, err := fires.wants(spaces())
	if err != nil || at.Name != "eu" || wanted.PolicyRef.Name != "default" || len(wanted.Targets) != 2 || wanted.Level != "debug" {
		t.Fatalf("%v %+v %v", at, wanted, err)
	}
	start := time.Now()
	if at.hasSince(start, wanted) {
		t.Error("nothing was asked yet")
	}
	at.Overrides = []shownOverride{{Spec: wanted, Mine: true, Created: start.Add(time.Minute), Status: json.RawMessage(`{"phase": "Ended"}`)}}
	if !at.hasSince(start, wanted) {
		t.Error("an alert that goes on would raise it again and again")
	}
	if at.hasSince(start.Add(time.Hour), wanted) {
		t.Error("an alert that fires again raises nothing")
	}
	for _, labels := range []map[string]string{{}, {"service_name": "shop"}, {"service_name": "other"}} {
		if _, _, err := (alert{Status: "firing", Labels: labels}).wants(spaces()); err == nil {
			t.Errorf("%v is enough", labels)
		}
	}
}
