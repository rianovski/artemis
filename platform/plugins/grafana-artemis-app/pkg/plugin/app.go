package plugin

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"regexp"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/grafana/grafana-plugin-sdk-go/backend"
	"github.com/grafana/grafana-plugin-sdk-go/backend/instancemgmt"
)

const ID = "artemis-rum-app"
const maxResponse = 4 << 20

var name = regexp.MustCompile(`^[a-zA-Z0-9_-]{1,64}$`)
var sessionID = regexp.MustCompile(`^[a-f0-9]{32}$`)
var groupID = regexp.MustCompile(`^[a-f0-9]{64}$`)

type Settings struct {
	OrgID    int64           `json:"orgId"`
	Projects []ProjectConfig `json:"projects"`
}

type ProjectConfig struct {
	ID       string   `json:"id"`
	Label    string   `json:"label"`
	Tenant   string   `json:"tenant"`
	Project  string   `json:"project"`
	QueryURL string   `json:"queryUrl"`
	Roles    []string `json:"roles"`
	Logins   []string `json:"logins,omitempty"`
}

type project struct {
	config ProjectConfig
	base   *url.URL
	token  string
	client *http.Client
	slots  chan struct{}
}

type App struct {
	orgID    int64
	projects map[string]*project
	order    []string
	slots    chan struct{}
}

var _ backend.CallResourceHandler = (*App)(nil)
var _ backend.CheckHealthHandler = (*App)(nil)
var _ instancemgmt.InstanceDisposer = (*App)(nil)

// New receives only Grafana's server-decrypted settings. Browser headers never select credentials.
func New(_ context.Context, settings backend.AppInstanceSettings) (instancemgmt.Instance, error) {
	invalid := errors.New("invalid Artemis app configuration")
	if len(settings.JSONData) > 65536 {
		return nil, invalid
	}
	var config Settings
	decoder := json.NewDecoder(bytes.NewReader(settings.JSONData))
	decoder.DisallowUnknownFields()
	if decoder.Decode(&config) != nil || decoder.Decode(new(any)) != io.EOF || config.OrgID <= 0 || len(config.Projects) == 0 || len(config.Projects) > 32 {
		return nil, invalid
	}
	app := &App{orgID: config.OrgID, projects: make(map[string]*project), slots: make(chan struct{}, 16)}
	for _, item := range config.Projects {
		if !name.MatchString(item.ID) || !name.MatchString(item.Tenant) || !name.MatchString(item.Project) || len(item.Label) == 0 || len(item.Label) > 128 || strings.ContainsAny(item.Label, "\r\n\x00") || len(item.Roles)+len(item.Logins) == 0 || len(item.Logins) > 128 {
			app.Dispose()
			return nil, invalid
		}
		for _, role := range item.Roles {
			if !slices.Contains([]string{"Viewer", "Editor", "Admin"}, role) {
				return nil, invalid
			}
		}
		for _, login := range item.Logins {
			if len(login) == 0 || len(login) > 256 || strings.ContainsAny(login, "\r\n\x00") {
				return nil, invalid
			}
		}
		base, err := url.Parse(item.QueryURL)
		if err != nil || len(item.QueryURL) > 2048 || base.Hostname() == "" || base.User != nil || base.RawQuery != "" || base.Fragment != "" || base.RawPath != "" || (base.Path != "" && base.Path != "/") {
			return nil, invalid
		}
		address, _ := netip.ParseAddr(base.Hostname())
		if base.Scheme != "https" && !(base.Scheme == "http" && (address.IsLoopback() || base.Hostname() == "localhost")) {
			return nil, invalid
		}
		token := settings.DecryptedSecureJSONData["rum:"+item.ID]
		if len(token) < 32 || len(token) > 256 || strings.IndexFunc(token, func(r rune) bool { return r < 33 || r > 126 }) >= 0 {
			return nil, invalid
		}
		if _, duplicate := app.projects[item.ID]; duplicate {
			return nil, invalid
		}
		tlsConfig := &tls.Config{MinVersion: tls.VersionTLS12}
		if ca := settings.DecryptedSecureJSONData["ca:"+item.ID]; ca != "" {
			if len(ca) > 65536 {
				return nil, invalid
			}
			tlsConfig.RootCAs = x509.NewCertPool()
			if !tlsConfig.RootCAs.AppendCertsFromPEM([]byte(ca)) {
				return nil, invalid
			}
		}
		transport := &http.Transport{
			Proxy: nil, TLSClientConfig: tlsConfig,
			DialContext:         (&net.Dialer{Timeout: 5 * time.Second, KeepAlive: 30 * time.Second}).DialContext,
			TLSHandshakeTimeout: 5 * time.Second, ResponseHeaderTimeout: 5 * time.Second,
			MaxConnsPerHost: 4, MaxIdleConns: 4, MaxIdleConnsPerHost: 4,
			IdleConnTimeout: time.Minute, DisableCompression: true,
		}
		app.projects[item.ID] = &project{config: item, base: base, token: token, slots: make(chan struct{}, 4), client: &http.Client{
			Transport: transport, Timeout: 10 * time.Second,
			CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
		}}
		app.order = append(app.order, item.ID)
	}
	return app, nil
}

func (a *App) Dispose() {
	for _, project := range a.projects {
		project.client.CloseIdleConnections()
	}
}

type healthResponse struct{ status int }

func (h *healthResponse) Send(response *backend.CallResourceResponse) error {
	h.status = response.Status
	return nil
}

func (a *App) CheckHealth(ctx context.Context, request *backend.CheckHealthRequest) (*backend.CheckHealthResult, error) {
	pc := request.PluginContext
	if pc.OrgID != a.orgID || pc.PluginID != ID || pc.User == nil || pc.User.Login == "" {
		return &backend.CheckHealthResult{Status: backend.HealthStatusError, Message: "An authorized Grafana user is required"}, nil
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	jobs := make(chan string, len(a.projects))
	for _, id := range a.order {
		if a.projects[id].allows(pc.User) {
			jobs <- id
		}
	}
	checked := len(jobs)
	close(jobs)
	if checked == 0 {
		return &backend.CheckHealthResult{Status: backend.HealthStatusError, Message: "No Artemis projects are granted to this user"}, nil
	}
	failed := make(chan string, checked)
	var workers sync.WaitGroup
	for range min(4, checked) {
		workers.Go(func() {
			for id := range jobs {
				response := &healthResponse{}
				err := a.CallResource(ctx, &backend.CallResourceRequest{PluginContext: pc, Method: "GET",
					Path: "projects/" + id + "/rum/sessions", URL: "/?limit=1"}, response)
				if err != nil || response.status != http.StatusOK {
					failed <- id
				}
			}
		})
	}
	workers.Wait()
	close(failed)
	if len(failed) != 0 {
		return &backend.CheckHealthResult{Status: backend.HealthStatusError, Message: "One or more granted project readers failed their TLS, credential or scope check"}, nil
	}
	return &backend.CheckHealthResult{Status: backend.HealthStatusOk, Message: "Granted project readers are reachable and match their configured scopes"}, nil
}

func (p *project) allows(user *backend.User) bool {
	return user != nil && user.Login != "" && (slices.Contains(p.config.Roles, user.Role) || slices.Contains(p.config.Logins, user.Login))
}

func reply(sender backend.CallResourceResponseSender, status int, body []byte) error {
	headers := map[string][]string{"Content-Type": {"application/json"}, "Cache-Control": {"no-store"}, "X-Content-Type-Options": {"nosniff"}}
	if status == http.StatusTooManyRequests {
		headers["Retry-After"] = []string{"1"}
	}
	return sender.Send(&backend.CallResourceResponse{Status: status, Headers: headers, Body: body})
}

func failure(sender backend.CallResourceResponseSender, status int) error {
	return reply(sender, status, []byte(`{"error":"Artemis request unavailable"}`))
}

func (a *App) CallResource(ctx context.Context, req *backend.CallResourceRequest, sender backend.CallResourceResponseSender) error {
	pc := req.PluginContext
	if pc.PluginID != ID || pc.OrgID != a.orgID || pc.User == nil || pc.User.Login == "" {
		return failure(sender, http.StatusForbidden)
	}
	if req.Method != http.MethodGet || len(req.Body) != 0 {
		return failure(sender, http.StatusMethodNotAllowed)
	}
	if len(req.Path) > 256 || len(req.URL) > 2048 || strings.ContainsAny(req.Path, "%\\?#") {
		return failure(sender, http.StatusBadRequest)
	}
	parsed, err := url.Parse(req.URL)
	if err != nil || len(parsed.RawQuery) > 1024 {
		return failure(sender, http.StatusBadRequest)
	}
	query, err := url.ParseQuery(parsed.RawQuery)
	if err != nil {
		return failure(sender, http.StatusBadRequest)
	}
	path := strings.TrimPrefix(req.Path, "/")
	if path == "projects" {
		if len(query) != 0 {
			return failure(sender, http.StatusBadRequest)
		}
		items := make([]map[string]string, 0, len(a.projects))
		for _, id := range a.order {
			p := a.projects[id]
			if p.allows(pc.User) {
				items = append(items, map[string]string{"id": id, "label": p.config.Label, "tenant": p.config.Tenant, "project": p.config.Project})
			}
		}
		body, _ := json.Marshal(map[string]any{"projects": items})
		return reply(sender, http.StatusOK, body)
	}
	parts := strings.Split(path, "/")
	if len(parts) < 4 || parts[0] != "projects" || parts[2] != "rum" {
		return failure(sender, http.StatusNotFound)
	}
	p, exists := a.projects[parts[1]]
	if !exists || !p.allows(pc.User) {
		return failure(sender, http.StatusNotFound)
	}
	upstreamPath, keys := route(parts[3:])
	if upstreamPath == "" {
		return failure(sender, http.StatusNotFound)
	}
	for key, values := range query {
		if !slices.Contains(keys, key) || len(values) != 1 || len(values[0]) > 256 || strings.ContainsRune(values[0], '\x00') {
			return failure(sender, http.StatusBadRequest)
		}
	}
	select {
	case a.slots <- struct{}{}:
		defer func() { <-a.slots }()
	default:
		return failure(sender, http.StatusTooManyRequests)
	}
	select {
	case p.slots <- struct{}{}:
		defer func() { <-p.slots }()
	default:
		return failure(sender, http.StatusTooManyRequests)
	}
	upstream := *p.base
	upstream.Path = upstreamPath
	upstream.RawQuery = query.Encode()
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, upstream.String(), nil)
	if err != nil {
		return failure(sender, http.StatusBadGateway)
	}
	request.Header.Set("Authorization", "Bearer "+p.token)
	request.Header.Set("Accept", "application/json")
	response, err := p.client.Do(request)
	if err != nil {
		return failure(sender, http.StatusBadGateway)
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		status := response.StatusCode
		if status != 400 && status != 404 && status != 429 && status != 503 {
			status = http.StatusBadGateway
		}
		return failure(sender, status)
	}
	if response.Header.Get("X-Artemis-Tenant") != p.config.Tenant || response.Header.Get("X-Artemis-Project") != p.config.Project {
		return failure(sender, http.StatusBadGateway)
	}
	if response.Header.Get("Content-Encoding") != "" || response.ContentLength > maxResponse {
		return failure(sender, http.StatusBadGateway)
	}
	body, err := io.ReadAll(io.LimitReader(response.Body, maxResponse+1))
	if err != nil || len(body) > maxResponse || !json.Valid(body) {
		return failure(sender, http.StatusBadGateway)
	}
	return reply(sender, http.StatusOK, body)
}

func route(parts []string) (string, []string) {
	page := []string{"after", "limit"}
	path := "/api/v1/rum/" + strings.Join(parts, "/")
	if len(parts) == 1 && parts[0] == "sessions" {
		return path, page
	}
	if len(parts) == 2 && parts[0] == "explore" {
		if parts[1] == "sessions" || parts[1] == "overview" {
			return path, []string{"after", "limit", "from_ms", "to_ms", "platform", "application", "release", "has_error"}
		}
		if parts[1] == "error-groups" {
			return path, page
		}
	}
	if len(parts) >= 2 && parts[0] == "sessions" && sessionID.MatchString(parts[1]) {
		if len(parts) == 2 {
			return path, nil
		}
		if len(parts) == 3 {
			switch parts[2] {
			case "summary":
				return path, nil
			case "streams", "timeline", "error-groups":
				return path, page
			case "events":
				return path, []string{"stream_id", "epoch", "after_sequence", "limit"}
			}
		}
	}
	if len(parts) >= 2 && parts[0] == "error-groups" && groupID.MatchString(parts[1]) {
		path = "/api/v1/rum/explore/" + strings.Join(parts, "/")
		if len(parts) == 2 {
			return path, nil
		}
		if len(parts) == 3 && (parts[2] == "sessions" || parts[2] == "releases") {
			return path, page
		}
	}
	return "", nil
}
