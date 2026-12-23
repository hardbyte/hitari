package main

import (
	"encoding/json"
	"io"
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
	c := &cluster{"apps", server.URL, server.Client(), func() (string, error) { return "secret", nil }}

	var code int
	sender := backend.CallResourceResponseSenderFunc(func(r *backend.CallResourceResponse) error {
		if r.Status != 0 {
			code = r.Status
		}
		return nil
	})
	err := httpadapter.New(routes(fleet{c})).CallResource(t.Context(), &backend.CallResourceRequest{
		PluginContext: backend.PluginContext{User: user}, Method: method, Path: path, URL: path, Body: []byte(body),
	}, sender)
	if err != nil {
		t.Fatal(err)
	}
	return code, asked, sent
}

func TestAPersonAsksAsThemselves(t *testing.T) {
	user := &backend.User{Login: "ana@example.com", Role: "Editor"}
	body := `{"service": "shop", "logs": "debug", "reason": "slow", "requestedBy": "ben", "policyRef": {"name": "default"}}`
	code, asked, sent := ask(t, user, "POST", "apps/shop/overrides", body)
	if code != 200 || len(asked) != 1 {
		t.Fatalf("%d after %d requests", code, len(asked))
	}
	name := "system:serviceaccount:hitari-grafana-people:ana-40example.com"
	header := asked[0].Header
	if header.Get("Impersonate-User") != name || header.Get("Impersonate-Group") != "hitari:grafana:editor" {
		t.Errorf("asked as %v", header)
	}
	if asked[0].URL.Query().Get("fieldValidation") != "Strict" {
		t.Error("an older definition would drop what it doesn't know")
	}
	if !strings.Contains(sent, `"requestedBy":"`+name+`"`) || strings.Contains(sent, "ben") {
		t.Errorf("sent %s", sent)
	}
}

func TestEndingLeavesARecordWhereItCan(t *testing.T) {
	for refusal, wanted := range map[string]string{
		"": "PATCH",
		`{"code": 403, "message": "cannot patch resource"}`:                                 "PATCH DELETE",
		`{"code": 400, "message": "strict decoding error: unknown field \"spec.endedBy\""}`: "PATCH DELETE",
		`{"code": 500, "message": "try again"}`:                                             "PATCH",
	} {
		var asked []string
		var sent string
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			asked = append(asked, r.Method)
			if r.Method == "PATCH" {
				body, _ := io.ReadAll(r.Body)
				sent = string(body)
				if refusal != "" {
					var status struct{ Code int }
					json.Unmarshal([]byte(refusal), &status)
					w.WriteHeader(status.Code)
					w.Write([]byte(refusal))
				}
			}
		}))
		c := &cluster{"apps", server.URL, server.Client(), func() (string, error) { return "secret", nil }}
		_, err := c.end(person{username: "ana"}, httptest.NewRequest("DELETE", "/", nil))
		server.Close()
		if strings.Join(asked, " ") != wanted || sent != `{"spec":{"endedBy":"ana"}}` {
			t.Errorf("%s: asked %v with %s", refusal, asked, sent)
		}
		if (err != nil) != strings.Contains(refusal, "500") {
			t.Errorf("%s: %v", refusal, err)
		}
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
	for _, path := range []string{"apps/shop/overrides/a%2F..%2Fb", "apps/shop/overrides/%2e%2e", "apps/a%2Fb/overrides/c", "other/shop/overrides/c"} {
		if code, asked, _ := ask(t, user, "DELETE", path, ""); code == 200 || len(asked) != 0 {
			t.Errorf("%s: %d after %d requests", path, code, len(asked))
		}
	}
}

func TestAFiringAlertSetsALevelOnce(t *testing.T) {
	spaces := func() []*space {
		running := []runningService{{Name: "shop", Instances: 2}}
		return []*space{
			{Cluster: "apps", Name: "eu", Policies: []shownPolicy{{Name: "strict", Services: running}, {Name: "default", Services: running}}},
			{Cluster: "apps", Name: "us", Policies: []shownPolicy{{Name: "strict", Services: running}}},
		}
	}
	fires := alert{Status: "firing", Labels: map[string]string{"alertname": "Errors", "service_name": "shop", "namespace": "eu"},
		Annotations: map[string]string{"hitari_traces": "shop::prices=debug", "hitari_when": `customer.id == "42"`}}
	at, wanted, err := fires.wants(spaces())
	if err != nil || at.Name != "eu" || wanted.PolicyRef.Name != "default" || wanted.Logs != "" || wanted.Traces != "shop::prices=debug" || wanted.When != `customer.id == "42"` {
		t.Fatalf("%v %+v %v", at, wanted, err)
	}
	start := time.Now()
	if at.hasSince(start, wanted) {
		t.Error("nothing was asked yet")
	}
	at.Overrides = []shownOverride{{Spec: wanted, Mine: true, Created: start.Add(time.Minute), Status: json.RawMessage(`{"phase": "Ended"}`)}}
	if !at.hasSince(start, wanted) {
		t.Error("an alert that goes on would set the level again and again")
	}
	if at.hasSince(start.Add(time.Hour), wanted) {
		t.Error("an alert that fires again sets no level")
	}
	for _, labels := range []map[string]string{
		{}, {"service_name": "shop"}, {"service_name": "other"},
		{"service_name": "shop", "namespace": "eu", "cluster": "other"},
	} {
		if _, _, err := (alert{Status: "firing", Labels: labels}).wants(spaces()); err == nil {
			t.Errorf("%v is enough", labels)
		}
	}
}

func TestAClusterThatDoesNotAnswerHidesNoOther(t *testing.T) {
	good := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Write([]byte(`{"items": [{"metadata": {"name": "default", "namespace": "shop"}}]}`))
	}))
	defer good.Close()
	bad := httptest.NewServer(http.NotFoundHandler())
	bad.Close()
	token := func() (string, error) { return "secret", nil }
	both := fleet{{"bad", bad.URL, http.DefaultClient, token}, {"good", good.URL, http.DefaultClient, token}}
	spaces, problems := both.spaces(t.Context(), person{"ana", "hitari:grafana:editor"})
	if len(spaces) != 1 || spaces[0].Cluster != "good" || len(problems) != 1 || problems[0].Cluster != "bad" {
		t.Errorf("%v %v", spaces, problems)
	}
}

func TestSettingsNameTheClusters(t *testing.T) {
	read := func(clusters string, secrets map[string]string) ([]*cluster, error) {
		data := []byte(`{"clusters": [` + clusters + `]}`)
		return clustersOf(backend.AppInstanceSettings{JSONData: data, DecryptedSecureJSONData: secrets})
	}
	secrets := map[string]string{"token.apps": "secret"}
	clusters, err := read(`{"name": "apps", "url": "https://apps.example.com/"}`, secrets)
	if err != nil || len(clusters) != 1 || clusters[0].url != "https://apps.example.com" {
		t.Fatalf("%v %v", clusters, err)
	}
	if token, err := clusters[0].token(); token != "secret" || err != nil {
		t.Errorf("%q %v", token, err)
	}
	for _, wrong := range []string{
		`{"name": "apps", "url": "http://apps.example.com"}`,
		`{"name": "a/b", "url": "https://apps.example.com", "tokenFile": "/token"}`,
		`{"name": "other", "url": "https://apps.example.com"}`,
		`{"name": "apps", "url": "https://apps.example.com", "ca": "none"}`,
		`{"name": "apps", "url": "https://a.example.com"}, {"name": "apps", "url": "https://b.example.com"}`,
	} {
		if _, err := read(wrong, secrets); err == nil {
			t.Errorf("%s is accepted", wrong)
		}
	}
}
