package artemis

import (
	"context"
	"crypto/ed25519"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

// RegistryReleases finds the newest agent build in the agent's own image
// repository: the highest release tag (vX.Y.Z), pinned to its digest. Test
// builds (vX.Y.Z-shadow.N) are never offered: a cluster runs one only when
// someone installs it by hand. It reads the OCI
// distribution API, anonymously or with a login, and keeps the answer
// for a while, so a controller's poll never waits on the registry.
type RegistryReleases struct {
	repository string // registry host and path, e.g. ghcr.io/rianovski/artemis-sensor
	client     *http.Client
	ttl        time.Duration
	keys       []ed25519.PublicKey // who signs releases; none: not checked
	login      RegistryLogin

	mu      sync.Mutex
	release AgentRelease
	err     error
	at      time.Time

	// Host packages per version and OS (a release never changes).
	pkgMu    sync.Mutex
	packages map[string]HostPackage
	// Signatures found, per kind, version and digest.
	signatures map[string]string
}

// DefaultAgentImage is the repository installed agents pull.
const DefaultAgentImage = "ghcr.io/rianovski/artemis-sensor"

func NewRegistryReleases(repository string) *RegistryReleases {
	return &RegistryReleases{repository: strings.TrimSuffix(strings.TrimSpace(repository), "/"),
		client: &http.Client{Timeout: 15 * time.Second}, ttl: 2 * time.Minute, keys: releaseKeys(releaseKeyFile)}
}

// RegistryLogin reads a private registry; the zero value is anonymous.
type RegistryLogin struct{ Username, Password string }

func (l RegistryLogin) set() bool { return l.Password != "" }

// WithLogin signs in to the registry. Agents never get the login.
func (r *RegistryReleases) WithLogin(login RegistryLogin) *RegistryReleases {
	r.login = login
	return r
}

func (r *RegistryReleases) Latest(ctx context.Context) (AgentRelease, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.at.IsZero() && time.Since(r.at) < r.ttl {
		return r.release, r.err
	}
	release, err := r.read(ctx)
	if err != nil && r.release.Image != "" {
		// Keep the last good answer while the registry is away.
		r.at = time.Now().Add(-r.ttl + time.Minute)
		return r.release, nil
	}
	r.release, r.err, r.at = release, err, time.Now()
	return release, err
}

func (r *RegistryReleases) read(ctx context.Context) (AgentRelease, error) {
	host, path, ok := strings.Cut(r.repository, "/")
	if !ok || host == "" || path == "" {
		return AgentRelease{}, fmt.Errorf("%w: repository %q", ErrNoAgentRelease, r.repository)
	}
	base := "https://" + host + "/v2/" + path
	var tags struct {
		Tags []string `json:"tags"`
	}
	body, token, err := r.get(ctx, base+"/tags/list?n=1000", "")
	if err != nil {
		return AgentRelease{}, err
	}
	if err := json.Unmarshal(body, &tags); err != nil {
		return AgentRelease{}, fmt.Errorf("registry tags: %w", err)
	}
	newest := ""
	for _, tag := range tags.Tags {
		if IsAgentRelease(tag) && (newest == "" || NewerVersion(tag, newest)) {
			newest = tag
		}
	}
	if newest == "" {
		return AgentRelease{}, ErrNoAgentRelease
	}
	digest, err := r.digest(ctx, base+"/manifests/"+newest, token)
	if err != nil {
		return AgentRelease{}, err
	}
	image := r.repository + ":" + newest
	if strings.HasPrefix(digest, "sha256:") {
		image += "@" + digest
	}
	return AgentRelease{Version: newest, Image: image}, nil
}

const manifestTypes = "application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, " +
	"application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json"

func (r *RegistryReleases) get(ctx context.Context, target, token string) ([]byte, string, error) {
	response, token, err := r.do(ctx, http.MethodGet, target, token)
	if err != nil {
		return nil, token, err
	}
	defer response.Body.Close()
	body, err := io.ReadAll(io.LimitReader(response.Body, 4<<20))
	return body, token, err
}

func (r *RegistryReleases) digest(ctx context.Context, target, token string) (string, error) {
	response, _, err := r.do(ctx, http.MethodHead, target, token)
	if err != nil {
		return "", err
	}
	response.Body.Close()
	return response.Header.Get("Docker-Content-Digest"), nil
}

// do sends a request, fetching a pull token when the registry asks for one.
var packageClient = &http.Client{Timeout: 10 * time.Minute}

func (r *RegistryReleases) do(ctx context.Context, method, target, token string) (*http.Response, string, error) {
	for attempt := 0; attempt < 2; attempt++ {
		request, err := http.NewRequestWithContext(ctx, method, target, nil)
		if err != nil {
			return nil, token, err
		}
		request.Header.Set("Accept", manifestTypes)
		if token != "" {
			request.Header.Set("Authorization", "Bearer "+token)
		}
		client := r.client
		if strings.Contains(target, "/blobs/") {
			// A host package streamed to an administrator: minutes, not seconds.
			client = packageClient
		}
		response, err := client.Do(request)
		if err != nil {
			return nil, token, err
		}
		if response.StatusCode == http.StatusUnauthorized && token == "" {
			challenge := response.Header.Get("Www-Authenticate")
			response.Body.Close()
			if token, err = r.token(ctx, challenge); err != nil {
				return nil, "", err
			}
			continue
		}
		if response.StatusCode != http.StatusOK {
			response.Body.Close()
			return nil, token, fmt.Errorf("registry %s %s: %d", method, target, response.StatusCode)
		}
		return response, token, nil
	}
	return nil, token, errors.New("registry refused the pull token")
}

func (r *RegistryReleases) token(ctx context.Context, challenge string) (string, error) {
	scheme, params, _ := strings.Cut(challenge, " ")
	if !strings.EqualFold(scheme, "Bearer") {
		return "", fmt.Errorf("registry asks for %q", scheme)
	}
	fields := map[string]string{}
	for _, part := range strings.Split(params, ",") {
		if key, value, ok := strings.Cut(strings.TrimSpace(part), "="); ok {
			fields[key] = strings.Trim(value, `"`)
		}
	}
	realm, err := url.Parse(fields["realm"])
	if err != nil || realm.Scheme != "https" {
		return "", fmt.Errorf("registry token realm %q", fields["realm"])
	}
	query := realm.Query()
	for _, key := range []string{"service", "scope"} {
		if fields[key] != "" {
			query.Set(key, fields[key])
		}
	}
	realm.RawQuery = query.Encode()
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, realm.String(), nil)
	if err != nil {
		return "", err
	}
	// The login goes to the registry itself only, wherever the challenge points.
	if host, _, _ := strings.Cut(r.repository, "/"); r.login.set() && strings.EqualFold(realm.Host, host) {
		request.SetBasicAuth(r.login.Username, r.login.Password)
	}
	response, err := r.client.Do(request)
	if err != nil {
		return "", err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return "", fmt.Errorf("registry token: %d", response.StatusCode)
	}
	var answer struct {
		Token       string `json:"token"`
		AccessToken string `json:"access_token"`
	}
	if err := json.NewDecoder(io.LimitReader(response.Body, 1<<20)).Decode(&answer); err != nil {
		return "", err
	}
	if answer.Token == "" {
		answer.Token = answer.AccessToken
	}
	if answer.Token == "" {
		return "", errors.New("registry token: empty")
	}
	return answer.Token, nil
}
