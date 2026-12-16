package artemis

import (
	"context"
	"crypto/ecdsa"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"encoding/pem"
	"errors"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

type fixedHostReleases struct{ version string }

func (f fixedHostReleases) Latest(context.Context) (AgentRelease, error) {
	return AgentRelease{Version: f.version}, nil
}

func (f fixedHostReleases) Package(_ context.Context, version, osName string) (HostPackage, error) {
	return HostPackage{Version: version, OS: osName, URL: "https://hub.example/v2/artemis/artemis-sensor-host/blobs/sha256:" + osName,
		Digest: "sha256:" + osName, Size: 42}, nil
}

func TestHostUpdateOnlyMovesForward(t *testing.T) {
	e := (&Enrollment{}).WithHostReleases(fixedHostReleases{"v0.19.1"})
	ctx := context.Background()
	group := AgentCluster{DesiredState: AgentRun, AutoUpdate: true}
	host := HostReport{Name: "web01", OS: "windows", Arch: "x86_64", Version: "v0.19.0"}
	update := e.hostUpdate(ctx, group, host)
	if update == nil || update.Version != "v0.19.1" || update.SHA256 != "windows" || update.Size != 42 {
		t.Fatalf("update = %+v", update)
	}
	host.Version = "v0.19.1"
	if u := e.hostUpdate(ctx, group, host); u != nil {
		t.Fatalf("no update for the same version, got %+v", u)
	}
	host.Version, group.AutoUpdate = "v0.19.0", false
	if u := e.hostUpdate(ctx, group, host); u != nil {
		t.Fatalf("manual-only group got %+v", u)
	}
	group.UpdateTo = "registry.example.com/artemis/artemis-sensor-host:v0.19.1"
	if u := e.hostUpdate(ctx, group, host); u == nil || u.Version != "v0.19.1" {
		t.Fatalf("pinned update = %+v", u)
	}
	host.Arch = "aarch64"
	if u := e.hostUpdate(ctx, group, host); u != nil {
		t.Fatalf("arm host got an amd64 package: %+v", u)
	}
}

func TestHostGroupEnrollment(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	ca, _ := testEnrollCA(t)
	enrollment := NewEnrollment(store, func() (*EnrollCA, error) { return ca, nil }).WithHostReleases(fixedHostReleases{"v0.19.1"})
	if _, _, err := store.CreateEnrollTokenKind(ctx, "iis-hosts", "admin", 90, "vm"); !errors.Is(err, ErrInvalidEnrollKind) {
		t.Fatalf("kind vm: %v", err)
	}
	token, created, err := store.CreateEnrollTokenKind(ctx, "iis-hosts", "admin", 90, EnrollKindHosts)
	if err != nil || created.Kind != EnrollKindHosts || created.ExpiresAt.Sub(created.CreatedAt) < 6*24*time.Hour {
		t.Fatalf("hosts token: %+v %v", created, err)
	}
	enroll := func(host string) (*ecdsa.PrivateKey, EnrollIssued) {
		key := newKey(t)
		der, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
		if err != nil {
			t.Fatal(err)
		}
		issued, err := enrollment.EnrollAs(ctx, token, "iis-hosts", host, string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der})), "test")
		if err != nil {
			t.Fatalf("enroll %s: %v", host, err)
		}
		return key, issued
	}
	// One token, two hosts, two keys: a cluster token would refuse the second.
	key1, issued1 := enroll("web01")
	_, _ = enroll("WEB02")
	if _, err := enrollment.EnrollAs(ctx, token, "iis-hosts", "bad host!", "", "test"); !errors.Is(err, ErrEnrollRefused) {
		t.Fatalf("bad host name: %v", err)
	}
	// The one-line install downloads the package with the same token.
	if live, err := enrollment.HostsTokenLive(ctx, token); err != nil || !live {
		t.Fatalf("hosts token live: %v %v", live, err)
	}
	clusterToken, _, err := store.CreateEnrollTokenKind(ctx, "some-cluster", "admin", 90, EnrollKindCluster)
	if err != nil {
		t.Fatal(err)
	}
	for _, other := range []string{clusterToken, "aet_unknown", ""} {
		if live, err := enrollment.HostsTokenLive(ctx, other); err != nil || live {
			t.Fatalf("token %q live: %v %v", other, live, err)
		}
	}
	ask := func(report AgentReport) (AgentControlAnswer, error) {
		payload, _ := json.Marshal(report)
		sum := sha256.Sum256(payload)
		sig, err := ecdsa.SignASN1(rand.Reader, key1, sum[:])
		if err != nil {
			t.Fatal(err)
		}
		return enrollment.Control(ctx, issued1.Certificate, string(payload), base64.StdEncoding.EncodeToString(sig))
	}
	report := AgentReport{Cluster: "iis-hosts", Time: time.Now().Unix(), State: AgentRun, Component: HostComponent,
		Host: &HostReport{Name: "web01", OS: "windows", OSVersion: "Windows Server 2022", Arch: "x86_64", Version: "v0.19.0",
			Platform: "windows", IIS: true, IISSites: []string{"Default Web Site", "api"}}}
	answer, err := ask(report)
	if err != nil {
		t.Fatal(err)
	}
	if answer.State != AgentRun || answer.Update == nil || answer.Update.Version != "v0.19.1" {
		t.Fatalf("answer = %+v", answer)
	}
	if _, err := store.SetHostApm(ctx, "iis-hosts", "api'pool", HostApmChoice{On: true}, "admin"); !errors.Is(err, ErrInvalidHostApm) {
		t.Fatalf("bad target: %v", err)
	}
	if _, err := store.SetHostApm(ctx, "iis-hosts", "TelephonyApi", HostApmChoice{On: true}, "admin"); err != nil {
		t.Fatal(err)
	}
	report.Time = time.Now().Unix()
	report.Host.Apm = &[]HostApmTarget{{Kind: "pool", Name: "TelephonyApi", Service: "telephonyapi"}, {Kind: "pool", Name: "DefaultAppPool"}}
	if answer, err = ask(report); err != nil || len(answer.HostApm) != 1 || answer.HostApm[0].Name != "TelephonyApi" || !answer.HostApm[0].On {
		t.Fatalf("apm answer = %+v %v", answer, err)
	}
	if err := store.SetAgentCluster(ctx, "iis-hosts", AgentActionPause, "admin", nil); err != nil {
		t.Fatal(err)
	}
	report.Time = time.Now().Unix()
	if answer, err = ask(report); err != nil || answer.State != AgentPaused || answer.Update != nil {
		t.Fatalf("paused answer = %+v %v", answer, err)
	}
	clusters, err := store.AgentClusters(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var group *AgentCluster
	for i := range clusters {
		if clusters[i].Cluster == "iis-hosts" {
			group = &clusters[i]
		}
	}
	if group == nil || group.Platform != HostPlatform || len(group.Hosts) != 2 {
		t.Fatalf("group = %+v", group)
	}
	web01 := group.Hosts[0]
	if web01.Name != "web01" || web01.OS != "windows" || !web01.IIS || len(web01.IISSites) != 2 || web01.LastSeenAt == nil {
		t.Fatalf("web01 = %+v", web01)
	}
	if len(web01.Apm) != 2 || web01.Apm[0].Name != "TelephonyApi" || !group.HostApm["TelephonyApi"].On {
		t.Fatalf("apm: host %+v group %+v", web01.Apm, group.HostApm)
	}
	if group.Hosts[1].Apm != nil {
		t.Fatalf("web02 reported no apm: %+v", group.Hosts[1].Apm)
	}
	if group.Hosts[1].Name != "web02" || group.Hosts[1].LastSeenAt != nil || group.Hosts[1].EnrolledAt == nil {
		t.Fatalf("web02 = %+v", group.Hosts[1])
	}
	if err := store.ForgetAgentHost(ctx, "iis-hosts", "web02", "admin"); err != nil {
		t.Fatal(err)
	}
	if err := store.ForgetAgentHost(ctx, "iis-hosts", "web02", "admin"); !errors.Is(err, ErrUnknownHost) {
		t.Fatalf("forget twice: %v", err)
	}
}
