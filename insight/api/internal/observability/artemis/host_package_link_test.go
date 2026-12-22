package artemis

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestHostPackageLinks(t *testing.T) {
	login := RegistryLogin{Username: "u", Password: "secret"}
	links := NewHostPackageLinks("https://insight.example.com/", "/p", login)
	link := links.Link("v1.2.3", "linux")
	u, err := url.Parse(link)
	if err != nil || !strings.HasPrefix(link, "https://insight.example.com/p?") || strings.Contains(link, "secret") {
		t.Fatalf("link %q: %v", link, err)
	}
	// Another replica with the same login agrees.
	if !NewHostPackageLinks("https://insight.example.com", "/p", login).Valid(u.Query()) {
		t.Fatal("a fresh link was refused")
	}
	for name, change := range map[string]func(url.Values){
		"another version": func(q url.Values) { q.Set("version", "v1.2.4") },
		"another OS":      func(q url.Values) { q.Set("os", "windows") },
		"a later expiry":  func(q url.Values) { q.Set("expires", "99999999999") },
		"no signature":    func(q url.Values) { q.Del("signature") },
		"expired": func(q url.Values) {
			past := strconv.FormatInt(time.Now().Add(-time.Second).Unix(), 10)
			q.Set("expires", past)
			q.Set("signature", links.sign("v1.2.3", "linux", past))
		},
	} {
		q := u.Query()
		change(q)
		if links.Valid(q) {
			t.Errorf("%s was accepted", name)
		}
	}
	if NewHostPackageLinks("https://insight.example.com", "/p", RegistryLogin{Username: "u", Password: "new"}).Valid(u.Query()) {
		t.Error("a link outlived its login")
	}
	if NewHostPackageLinks("http://insight.example.com", "/p", login) != nil || NewHostPackageLinks("https://x", "/p", RegistryLogin{}) != nil {
		t.Error("links without https or a login")
	}
	var none *HostPackageLinks
	if none.Valid(u.Query()) {
		t.Error("no links accept nothing")
	}
}

// A private registry: the pull token needs the login, and a challenge that
// points elsewhere never receives it.
func TestPrivateRegistryLogin(t *testing.T) {
	elsewhere := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "" {
			t.Error("the login went to another host")
		}
		http.Error(w, "no", http.StatusForbidden)
	}))
	defer elsewhere.Close()
	realm := ""
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/token" {
			if user, password, _ := r.BasicAuth(); user != "u" || password != "secret" {
				http.Error(w, "no", http.StatusForbidden)
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]string{"token": "pull"})
			return
		}
		if r.Header.Get("Authorization") != "Bearer pull" {
			w.Header().Set("Www-Authenticate", `Bearer realm="`+realm+`",service="s",scope="repository:a/agent:pull"`)
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		if strings.HasSuffix(r.URL.Path, "/tags/list") {
			_ = json.NewEncoder(w).Encode(map[string]any{"tags": []string{"v1.0.0", "v1.2.3", "v1.2.3.sig"}})
			return
		}
		w.Header().Set("Docker-Content-Digest", testReleaseDigest)
	}))
	defer server.Close()
	registry := func(login RegistryLogin) *RegistryReleases {
		r := NewRegistryReleases(strings.TrimPrefix(server.URL, "https://") + "/a/agent").WithLogin(login)
		r.client = server.Client()
		return r
	}
	login := RegistryLogin{Username: "u", Password: "secret"}
	realm = server.URL + "/token"
	if got, err := registry(login).Latest(context.Background()); err != nil || got.Version != "v1.2.3" {
		t.Fatalf("with the login: %+v, %v", got, err)
	}
	if _, err := registry(RegistryLogin{}).Latest(context.Background()); err == nil {
		t.Fatal("read a private registry without a login")
	}
	realm = elsewhere.URL + "/token"
	if _, err := registry(login).Latest(context.Background()); err == nil {
		t.Fatal("a token from elsewhere was accepted")
	}
}
