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
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestAgentControlLifecycle(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	ca, _ := testEnrollCA(t)
	const repo = "registry.example.com/artemis/artemis-sensor"
	release := AgentRelease{Version: "v0.1.0-shadow.105", Image: repo + ":v0.1.0-shadow.105@sha256:bb"}
	enrollment := NewEnrollment(store, func() (*EnrollCA, error) { return ca, nil }).WithReleases(fixedReleases{release})

	key := newKey(t)
	der, err := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, key)
	if err != nil {
		t.Fatal(err)
	}
	token, _, err := store.CreateEnrollToken(ctx, "control-test", "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	issued, err := enrollment.Enroll(ctx, token, "control-test", string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der})), "test")
	if err != nil {
		t.Fatal(err)
	}
	ask := func(signer *ecdsa.PrivateKey, report AgentReport) (AgentControlAnswer, error) {
		payload, _ := json.Marshal(report)
		sum := sha256.Sum256(payload)
		sig, err := ecdsa.SignASN1(rand.Reader, signer, sum[:])
		if err != nil {
			t.Fatal(err)
		}
		return enrollment.Control(ctx, issued.Certificate, string(payload), base64.StdEncoding.EncodeToString(sig))
	}
	report := AgentReport{Cluster: "control-test", Time: time.Now().Unix(), State: AgentRun, Image: repo + ":v0.1.0-shadow.104@sha256:aa",
		Workloads: []AgentWorkload{{Kind: "DaemonSet", Name: "artemis-sensor", Desired: 3, Ready: 3, Updated: 3}}}

	answer, err := ask(key, report)
	if err != nil || answer.State != AgentRun || answer.Image != release.Image {
		t.Fatalf("first check-in: %+v %v", answer, err)
	}
	if _, err := ask(newKey(t), report); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("another key's signature: %v", err)
	}
	stale := report
	stale.Time = time.Now().Add(-time.Hour).Unix()
	if _, err := ask(key, stale); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("an old report: %v", err)
	}
	other := report
	other.Cluster = "someone-else"
	if _, err := ask(key, other); !errors.Is(err, ErrEnrollRefused) {
		t.Errorf("a report for another cluster: %v", err)
	}

	if err := store.SetAgentCluster(ctx, "control-test", AgentActionManualOnly, "admin", &release); err != nil {
		t.Fatal(err)
	}
	if answer, _ := ask(key, report); answer.Image != "" {
		t.Errorf("a manual cluster updated by itself: %+v", answer)
	}
	if err := store.SetAgentCluster(ctx, "control-test", AgentActionUpdate, "admin", &release); err != nil {
		t.Fatal(err)
	}
	if answer, _ := ask(key, report); answer.Image != release.Image {
		t.Errorf("update now: %+v", answer)
	}
	if err := store.SetAgentCluster(ctx, "control-test", AgentActionPause, "admin", nil); err != nil {
		t.Fatal(err)
	}
	if answer, _ := ask(key, report); answer.State != AgentPaused || answer.Image != "" {
		t.Errorf("paused: %+v", answer)
	}
	if err := store.SetAgentCluster(ctx, "control-test", AgentActionResume, "admin", nil); err != nil {
		t.Fatal(err)
	}
	if err := store.SetAgentCluster(ctx, "control-test", "explode", "admin", nil); !errors.Is(err, ErrInvalidAgentAction) {
		t.Errorf("unknown action: %v", err)
	}

	// Namespace policy: the default is everything at revision 0; a saved choice
	// raises the revision and reaches the controller; the controller's report
	// of what it sees and what it applied is kept, and an older controller's
	// report (no namespaces) leaves both alone.
	if answer, _ := ask(key, report); answer.Namespaces == nil || answer.Namespaces.Mode != NamespacesAll || answer.Namespaces.Revision != 0 {
		t.Errorf("default namespaces: %+v", answer.Namespaces)
	}
	policy, err := store.SetAgentNamespaces(ctx, "control-test", NamespacesInclude, []string{"shop", "api", "shop"}, "admin")
	if err != nil || policy.Revision != 1 || len(policy.Namespaces) != 2 || policy.Namespaces[0] != "api" {
		t.Fatalf("set namespaces: %+v %v", policy, err)
	}
	if again, err := store.SetAgentNamespaces(ctx, "control-test", NamespacesInclude, []string{"api", "shop"}, "admin"); err != nil || again.Revision != 1 {
		t.Errorf("saving the same choice raised the revision: %+v %v", again, err)
	}
	if _, err := store.SetAgentNamespaces(ctx, "control-test", NamespacesInclude, nil, "admin"); !errors.Is(err, ErrInvalidNamespacePolicy) {
		t.Errorf("include nothing: %v", err)
	}
	if answer, _ := ask(key, report); answer.Namespaces == nil || answer.Namespaces.Mode != NamespacesInclude || answer.Namespaces.Revision != 1 || len(answer.Namespaces.Namespaces) != 2 {
		t.Errorf("chosen namespaces: %+v", answer.Namespaces)
	}
	seen := []ReportedNamespace{{Name: "shop", Pods: 4}, {Name: "kube-system", Pods: 9, System: true}, {Name: "Bad_Name", Pods: 1}}
	applied := int64(1)
	withNamespaces := report
	withNamespaces.Namespaces, withNamespaces.NamespaceRevision = &seen, &applied
	if _, err := ask(key, withNamespaces); err != nil {
		t.Fatal(err)
	}
	if _, err := ask(key, report); err != nil {
		t.Fatal(err)
	}

	clusters, err := store.AgentClusters(ctx)
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range clusters {
		if c.Cluster == "control-test" && (c.AppliedNamespaceRevision == nil || *c.AppliedNamespaceRevision != 1 || len(c.SeenNamespaces) != 2 ||
			c.SeenNamespaces[0].Name != "kube-system" || c.NamespacePolicy.Mode != NamespacesInclude) {
			t.Errorf("namespaces listed: %+v %+v %+v", c.NamespacePolicy, c.AppliedNamespaceRevision, c.SeenNamespaces)
		}
	}
	if _, err := store.SetAgentNamespaces(ctx, "control-test", NamespacesAll, nil, "admin"); err != nil {
		t.Fatal(err)
	}
	clusters, err = store.AgentClusters(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var row *AgentCluster
	for i := range clusters {
		if clusters[i].Cluster == "control-test" {
			row = &clusters[i]
		}
	}
	if row == nil || row.DesiredState != AgentRun || row.Version != "v0.1.0-shadow.104" || row.LastSeenAt == nil || len(row.Workloads) != 1 || row.UpdateTo != "v0.1.0-shadow.105" {
		t.Fatalf("listed: %+v", row)
	}

	// APM per namespace: nothing is on by default; a saved choice raises the
	// revision and reaches the controller with the detected and overridden
	// workloads; a restart is sent until the controller reports it done; the
	// controller's report is kept, and an older controller's leaves it alone.
	if answer, _ := ask(key, report); answer.Apm == nil || len(answer.Apm.Namespaces) != 0 || answer.Apm.Workloads == nil || len(*answer.Apm.Workloads) != 0 {
		t.Errorf("default apm: %+v", answer.Apm)
	}
	enrollment.WithRuntimes(fixedRuntimes{{Namespace: "shop", Kind: "Deployment", Name: "orders", Container: "app", Runtime: "java"}})
	apm, err := store.SetAgentApm(ctx, "control-test", []string{"shop"}, map[string]string{"shop/Deployment/web": "nodejs"}, "admin")
	if err != nil || apm.Revision != 1 {
		t.Fatalf("set apm: %+v %v", apm, err)
	}
	if again, _ := store.SetAgentApm(ctx, "control-test", []string{"shop"}, map[string]string{"shop/Deployment/web": "nodejs"}, "admin"); again.Revision != 1 {
		t.Errorf("saving the same apm raised the revision: %+v", again)
	}
	if _, err := store.RestartApmWorkloads(ctx, "control-test", []ApmRestart{{Namespace: "api", Kind: "Deployment", Name: "orders"}}, "admin"); !errors.Is(err, ErrInvalidApmRestart) {
		t.Errorf("restart outside an APM namespace: %v", err)
	}
	// Restart all: the first goes to the controller, the second waits; asking again queues nothing twice.
	both := []ApmRestart{{Namespace: "shop", Kind: "Deployment", Name: "orders"}, {Namespace: "shop", Kind: "Deployment", Name: "web"}}
	queued, err := store.RestartApmWorkloads(ctx, "control-test", both, "admin")
	if err != nil || queued != 2 {
		t.Fatalf("restart: %d %v", queued, err)
	}
	if again, err := store.RestartApmWorkloads(ctx, "control-test", both, "admin"); err != nil || again != 0 {
		t.Fatalf("restart queued twice: %d %v", again, err)
	}
	answer, err = ask(key, report)
	if err != nil || answer.Apm == nil || answer.Apm.Revision != 1 || answer.Apm.Workloads == nil || len(*answer.Apm.Workloads) != 2 ||
		answer.Apm.Restart == nil || answer.Apm.Restart.ID != 1 {
		t.Fatalf("apm answer: %+v %v", answer.Apm, err)
	}
	apmApplied, done, webhook := int64(1), int64(1), ""
	rows := []ApmReported{{Namespace: "shop", Kind: "Deployment", Name: "orders", Pods: 2, Tracer: "none", Action: "inject-java", Current: 1},
		{Namespace: "shop", Kind: "Job", Name: "x", Pods: 1}}
	withApm := report
	withApm.ApmRevision, withApm.ApmRestartDone, withApm.ApmWebhook, withApm.Apm = &apmApplied, &done, &webhook, &rows
	// Done with 1: the same answer carries the queued web as restart 2.
	if answer, err := ask(key, withApm); err != nil || answer.Apm.Restart == nil || answer.Apm.Restart.ID != 2 || answer.Apm.Restart.Name != "web" {
		t.Fatalf("next queued restart: %+v %v", answer.Apm, err)
	}
	done = 2
	if answer, err := ask(key, withApm); err != nil || answer.Apm.Restart != nil {
		t.Fatalf("restart sent after done: %+v %v", answer.Apm, err)
	}
	// A restarted controller reports 0 done: the hub keeps 2 and sends nothing again.
	zero := int64(0)
	fresh := withApm
	fresh.ApmRestartDone = &zero
	if answer, err := ask(key, fresh); err != nil || answer.Apm.Restart != nil {
		t.Fatalf("restart replayed after the controller restarted: %+v %v", answer.Apm, err)
	}
	// A restart the controller could not do is kept by workload, and cleared when asked again.
	if n, err := store.RestartApmWorkloads(ctx, "control-test", both[:1], "admin"); err != nil || n != 1 {
		t.Fatalf("restart orders again: %d %v", n, err)
	}
	three := int64(3)
	failedRun := withApm
	failedRun.ApmRestartDone, failedRun.ApmRestartFailed = &three, &ApmRestartFailure{ID: 3, Message: "deployments.apps \"orders\" is forbidden"}
	if _, err := ask(key, failedRun); err != nil {
		t.Fatal(err)
	}
	if _, err := ask(key, failedRun); err != nil {
		t.Fatal(err)
	}
	failures := func() []ApmRestartFailure {
		list, err := store.AgentClusters(ctx)
		if err != nil {
			t.Fatal(err)
		}
		for _, c := range list {
			if c.Cluster == "control-test" {
				return c.ApmRestartFailures
			}
		}
		return nil
	}
	if f := failures(); len(f) != 1 || f[0].ID != 3 || f[0].Name != "orders" || f[0].Kind != "Deployment" || !strings.Contains(f[0].Message, "forbidden") || f[0].At == nil {
		t.Fatalf("failures: %+v", f)
	}
	if _, err := store.RestartApmWorkloads(ctx, "control-test", both[:1], "admin"); err != nil {
		t.Fatal(err)
	}
	if f := failures(); len(f) != 0 {
		t.Fatalf("failure kept after asking again: %+v", f)
	}
	if _, err := ask(key, report); err != nil {
		t.Fatal(err)
	}
	clusters, err = store.AgentClusters(ctx)
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range clusters {
		if c.Cluster == "control-test" && (c.AppliedApmRevision == nil || *c.AppliedApmRevision != 1 || len(c.ApmWorkloads) != 1 ||
			c.ApmWebhook == nil || *c.ApmWebhook != "" || c.ApmRestartDone == nil || len(c.ApmPolicy.Namespaces) != 1) {
			t.Errorf("apm listed: %+v %+v %+v %+v", c.ApmPolicy, c.AppliedApmRevision, c.ApmWorkloads, c.ApmWebhook)
		}
	}

	if serials, err := store.RevokedAgentSerials(ctx); err != nil || len(serials) != 0 {
		t.Fatalf("revoked before removal: %v %v", serials, err)
	}
	tokens, err := store.EnrollTokens(ctx)
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range tokens {
		if row.Cluster == "control-test" {
			if err := store.RevokeEnrollToken(ctx, row.ID, "admin"); err != nil {
				t.Fatal(err)
			}
		}
	}
	if answer, _ := ask(key, report); answer.State != AgentRemoved {
		t.Errorf("revoking the token did not remove the cluster: %+v", answer)
	}
	serials, err := store.RevokedAgentSerials(ctx)
	if err != nil || len(serials) == 0 {
		t.Fatalf("no serial for the edge: %v %v", serials, err)
	}
	if err := store.SetAgentCluster(ctx, "control-test", AgentActionResume, "admin", nil); !errors.Is(err, ErrInvalidAgentAction) {
		t.Errorf("a removed cluster resumed: %v", err)
	}

	// A new install of the same cluster runs; the old install's certificate stays removed.
	again, _, err := store.CreateEnrollToken(ctx, "control-test", "admin", 90)
	if err != nil {
		t.Fatal(err)
	}
	newKey2 := newKey(t)
	der2, _ := x509.CreateCertificateRequest(rand.Reader, &x509.CertificateRequest{}, newKey2)
	second, err := enrollment.Enroll(ctx, again, "control-test", string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE REQUEST", Bytes: der2})), "test")
	if err != nil {
		t.Fatal(err)
	}
	if answer, _ := ask(key, report); answer.State != AgentRemoved {
		t.Errorf("the removed install came back: %+v", answer)
	}
	payload, _ := json.Marshal(report)
	sum := sha256.Sum256(payload)
	sig, _ := ecdsa.SignASN1(rand.Reader, newKey2, sum[:])
	if answer, err := enrollment.Control(ctx, second.Certificate, string(payload), base64.StdEncoding.EncodeToString(sig)); err != nil || answer.State != AgentRun {
		t.Errorf("the new install: %+v %v", answer, err)
	}
}

type fixedRuntimes []DetectedRuntime

func (f fixedRuntimes) WorkloadRuntimes(context.Context, string) ([]DetectedRuntime, error) {
	return f, nil
}
