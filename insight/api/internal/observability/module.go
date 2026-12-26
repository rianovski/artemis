// Copyright (c) 2026 Moh. Ferian Fakhrul Zain. See LICENSE.

// Package observability is Artemis Insight's Observability module: Artemis's metrics, logs,
// traces and profiles read through the hub's mTLS query route, workspaces
// granted per team, monitors and security signals. The query and analysis
// code lives in ./artemis unchanged; ./httpapi serves it under
// /api/v1/observability; cmd/artemis-insight mounts both.
package observability

import (
	"context"
	"database/sql"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
	"artemis-insight/internal/observability/httpapi"
	"artemis-insight/internal/secretbox"
)

// Environment: these come from the deployment's Secret as variables.
// deployment's Secret as environment variables.
const (
	// EnabledEnv must be exactly "true" for the module to exist: without it
	// no table is created, no route is mounted and no runner starts.
	EnabledEnv = "ARTEMIS_OBSERVABILITY_ENABLED"
	// QueryURLEnv is the hub's query route.
	QueryURLEnv     = "ARTEMIS_QUERY_URL"
	QueryDefaultURL = "https://platform.example.com/query/prometheus"
	// QueryCertEnv/QueryKeyEnv: PEM (or base64 of it) of the client
	// certificate the query proxy accepts (CN=insight-query).
	QueryCertEnv = "ARTEMIS_QUERY_CLIENT_CERT"
	QueryKeyEnv  = "ARTEMIS_QUERY_CLIENT_KEY"
	// SpanRollupEnv "true": the hub records artemis:span_duration_bucket:rate1m
	// (artemis/spanrollup.go); set it only once the rule's history is replayed.
	SpanRollupEnv = "ARTEMIS_SPAN_ROLLUP"
	// ServiceRollupsEnv is the time (RFC 3339) since which the hub also
	// records the rollups per service, endpoint and hour
	// (artemis/callrollup.go, dayrollup.go). Reads from before it, and all
	// while it is unset, use the raw series.
	ServiceRollupsEnv = "ARTEMIS_SERVICE_ROLLUPS_SINCE"
)

// SourceHostsEnv lists the Git hosts stack frames may link to (comma
// separated, default git.example.com); SourceTokenEnv is a read-only token
// for them (a git PAT with Code: Read), from the deployment's Secret.
const (
	SourceHostsEnv     = "ARTEMIS_SOURCE_HOSTS"
	SourceTokenEnv     = "ARTEMIS_SOURCE_TOKEN"
	sourceDefaultHosts = "git.example.com"
)

func sourceHosts(env func(string) string) []string {
	raw := strings.TrimSpace(env(SourceHostsEnv))
	if raw == "" {
		raw = sourceDefaultHosts
	}
	var hosts []string
	for _, h := range strings.Split(raw, ",") {
		if h = strings.TrimSpace(h); h != "" {
			hosts = append(hosts, h)
		}
	}
	return hosts
}

// rollupsSince reads ServiceRollupsEnv; the zero time when it is unset or not
// a time, which leaves the rollups unread.
func rollupsSince(value string) time.Time {
	if value = strings.TrimSpace(value); value == "" {
		return time.Time{}
	}
	since, err := time.Parse(time.RFC3339, value)
	if err != nil {
		slog.Warn("service rollups not read: not an RFC 3339 time", "variable", ServiceRollupsEnv)
	}
	return since
}

// Path is where the module's API is mounted.
const Path = "/api/v1/observability"

// Lock keys: migrations, and the one replica that runs each background job.
const (
	migrationLock = 74210101
	monitorLease  = 74210102
	siemLease     = 74210103
	historyLease  = 74210104
	notifyLease   = 74210105
	siemRuleLease = 74210301
	azureLease    = 74210401
)

// Enabled reports whether the deployment switched the module on.
func Enabled(env func(string) string) bool {
	return strings.TrimSpace(env(EnabledEnv)) == "true"
}

// Module is the wired module.
type Module struct {
	db      *sql.DB
	store   *artemis.SQLAdapter
	handler *httpapi.ObservabilityHandler
	env     func(string) string
	// public answers agents and the hub; nil unless this is the control plane.
	public      *httpapi.ArtemisEnrollHandler
	hostInstall *httpapi.ArtemisHostInstallHandler
	// runtimes reads the language runtimes agents detect (APM per namespace).
	runtimes artemis.ApmRuntimes
	// labels reads the namespaces' own project labels (projects by namespace).
	labels artemis.NamespaceProjectLabels
	// symbols takes the SDKs' debug files, sdk serves the SDKs.
	symbols http.Handler
	sdk     http.Handler
	// azure reads the Azure resources workspaces check (nil without a principal).
	azure *artemis.AzureMonitor
}

// New wires the module over db; callers resolves who a request is.
func New(db *sql.DB, callers httpapi.CallerResolver) *Module {
	env := os.Getenv
	// The hub records the latency rollup (artemis-apm-rollup) with its history
	// replayed: latency queries read it instead of the raw histogram.
	artemis.EnableSpanRollup(env(SpanRollupEnv) == "true")
	artemis.EnableServiceRollups(rollupsSince(env(ServiceRollupsEnv)))
	store := artemis.NewSQLAdapter(db)
	metrics := artemis.NewService(&lazyArtemisQuerier{secret: env}).
		WithMobileSettings(store).WithIssueStates(store.IssueStates)
	// A page's answers outlive a deploy: the next API reads them back.
	if db != nil {
		metrics.KeepAnswersIn(store)
	}
	// The hub's controller grows a volume set to grow once it passes its mark.
	store.WithHubUsage(metrics.HubVolumeUsage)
	handler := httpapi.NewObservabilityHandler(metrics, store, callers).
		WithCatalog(store).
		WithDashboards(store).WithSavedViews(store).WithMonitors(store).WithSilences(store).
		WithNotebooks(store).WithIncidents(store).WithIssueStates(store)
	m := &Module{db: db, store: store, handler: handler, env: env, runtimes: metrics, labels: metrics}
	// Line of code (phase 17.0): links to git at the span's commit; with a
	// read-only token (ARTEMIS_SOURCE_TOKEN or _FILE) the code is shown too.
	// CVE panel and the Security page's ranking: OSV, FIRST EPSS and CISA
	// KEV through the environment's proxy (HTTPS_PROXY), cached in Postgres.
	handler.WithAdvisories(artemis.NewAdvisoryReader(nil, store))
	handler.WithPagePrewarm()
	handler.WithSources(artemis.NewSourceReader(sourceHosts(env), func() string { return m.secret(SourceTokenEnv) }))
	m.wireMobileSymbols(metrics)
	m.wireSynthetics(metrics)
	m.wireAzure()
	if ControlPlane(env) {
		m.wireControlPlane()
	}
	return m
}

// wireControlPlane makes Artemis Insight what agents and the hub talk to (plan step
// S5): Manage Observability's routes and the public agent routes. On unless
// ARTEMIS_OBSERVABILITY_CONTROL_PLANE=false: only one instance may write
// what agents read. Agents enroll against an intermediate CA, read on each
// request (PEM or base64 of it). Each can instead name
// a file as <NAME>_FILE (a mounted Secret): the trust bundle carries the
// public roots too and is larger than one environment value may be.
//
//	ARTEMIS_ENROLL_CA_CERT, ARTEMIS_ENROLL_CA_KEY, ARTEMIS_ENROLL_ROOT_CA,
//	ARTEMIS_ENROLL_TRUST_BUNDLE   without them enrollment answers 503
//	ARTEMIS_ENROLL_ML_DSA=on       agents may enroll for post-quantum certificates;
//	                              only for a hub edge that verifies them
//	ARTEMIS_HUB_CONTROL_KEY       the hub's controller asks with this key
//	ARTEMIS_SENSOR_IMAGE           where agent releases are read (default the public repository)
//	ARTEMIS_HOST_PACKAGE          where host (VM, Windows) packages are read (phase 18)
//	ARTEMIS_REGISTRY_USERNAME, ARTEMIS_REGISTRY_TOKEN   login that reads both when they
//	                              are private; hosts then update through ARTEMIS_PUBLIC_URL
//
// Notifications stay held until both OBSERVABILITY_NOTIFY_ENABLED=true and the
// administrator's switch are on; Run starts their sender.
func (m *Module) wireControlPlane() {
	repository := strings.TrimSpace(m.env("ARTEMIS_SENSOR_IMAGE"))
	if repository == "" {
		repository = artemis.DefaultAgentImage
	}
	login := artemis.RegistryLogin{Username: strings.TrimSpace(m.env("ARTEMIS_REGISTRY_USERNAME")), Password: strings.TrimSpace(m.secret("ARTEMIS_REGISTRY_TOKEN"))}
	releases := artemis.NewRegistryReleases(repository).WithLogin(login)
	hostRepository := strings.TrimSpace(m.env("ARTEMIS_HOST_PACKAGE"))
	if hostRepository == "" {
		hostRepository = artemis.DefaultHostPackage
	}
	hostPackages := artemis.NewRegistryReleases(hostRepository).WithLogin(login)
	links := artemis.NewHostPackageLinks(m.env(artemis.NotifyPublicURLEnv), httpapi.HostPackagePath, login)
	m.handler.WithEnrollTokens(m.store).WithAgentControl(m.store, releases).WithHostPackages(hostPackages).WithHubSettings(m.store).
		WithNotify(m.store, func() bool { return artemis.NotifyServerEnabled(m.env) }).
		WithNotifyChannels(notifyChannels{m.store, m.notifier(nil)}, func() bool { return artemis.NotifySMTPFrom(m.env, m.secret).Ready() })
	enrollment := artemis.NewEnrollment(m.store, func() (*artemis.EnrollCA, error) {
		return artemis.NewEnrollCA(pemValue(m.secret("ARTEMIS_ENROLL_CA_CERT")), pemValue(m.secret("ARTEMIS_ENROLL_CA_KEY")),
			pemValue(m.secret("ARTEMIS_ENROLL_ROOT_CA")), pemValue(m.secret("ARTEMIS_ENROLL_TRUST_BUNDLE")))
	}).WithReleases(releases).WithHostReleases(hostPackages).WithRuntimes(m.runtimes).WithNamespaceLabels(m.labels).
		WithMLDSA(strings.EqualFold(strings.TrimSpace(m.env("ARTEMIS_ENROLL_ML_DSA")), "on"))
	if links != nil {
		enrollment.WithHostPackageLinks(links.Link)
	} else if login.Password != "" {
		slog.Warn("observability: hosts cannot update from the private registry; ARTEMIS_PUBLIC_URL must be an https address")
	}
	m.hostInstall = httpapi.NewArtemisHostInstallHandler(enrollment, hostPackages).WithLinks(links)
	m.public = httpapi.NewArtemisEnrollHandler(enrollment).WithHubControl(m.store, strings.TrimSpace(m.secret("ARTEMIS_HUB_CONTROL_KEY")))
}

// notifyChannels keeps alert channels (the store) and tries them (the notifier).
type notifyChannels struct {
	*artemis.SQLAdapter
	tester *artemis.Notifier
}

func (n notifyChannels) TestNotifyChannel(ctx context.Context, id int64) error {
	return n.tester.TestNotifyChannel(ctx, id)
}

// notifier sends monitor notifications. The locks and addresses are read on
// every send:
//
//	OBSERVABILITY_NOTIFY_ENABLED          "true" lets this server send at all
//	OBSERVABILITY_NOTIFY_WEBHOOK_URL      what passes messages on to Teams chats
//	OBSERVABILITY_NOTIFY_WEBHOOK_SECRET   the secret it expects (or its _FILE)
//	ARTEMIS_SMTP_HOST, _PORT, _USERNAME, _PASSWORD, _FROM, _TLS   the mail relay
func (m *Module) notifier(log func(context.Context, string, error)) *artemis.Notifier {
	return &artemis.Notifier{
		Store:   m.store,
		Env:     m.env,
		Webhook: func() string { return artemis.NotifyWebhook(m.secret(artemis.NotifyWebhookEnv)) },
		Secret:  func() string { return m.secret(artemis.NotifySecretEnv) },
		SMTP:    func() artemis.NotifySMTP { return artemis.NotifySMTPFrom(m.env, m.secret) },
		Log:     log,
	}
}

// secret is name's environment value, else the contents of the file
// name_FILE points at ("" when neither is set or the file cannot be read).
func (m *Module) secret(name string) string {
	if value := m.env(name); value != "" {
		return value
	}
	path := strings.TrimSpace(m.env(name + "_FILE"))
	if path == "" {
		return ""
	}
	data, err := os.ReadFile(path)
	if err != nil {
		slog.Warn("observability: secret file unreadable", slog.String("name", name), slog.String("cause", err.Error()))
		return ""
	}
	return string(data)
}

// PublicPath is where agents and the hub's controller call (no session: a
// token, a certificate or the hub key is the credential).
const PublicPath = "/api/public/artemis/"

// SDKPath is where app teams fetch the mobile SDKs (no login).
const SDKPath = "/api/public/sdk/"

// PublicHandler serves PublicPath and SDKPath: the SDKs, the debug files their
// build tooling uploads, and (only as the control plane) agents and the hub.
func (m *Module) PublicHandler() http.Handler {
	mux := http.NewServeMux()
	mux.Handle(SDKPath, m.sdk)
	for _, route := range httpapi.MobileSymbolsRoutes {
		mux.Handle(route, m.symbols)
	}
	if m.public != nil {
		mux.Handle(PublicPath, m.public)
	}
	if m.hostInstall != nil {
		for _, route := range []string{httpapi.HostInstallShPath, httpapi.HostInstallPs1Path, httpapi.HostPackagePath} {
			mux.Handle(route, m.hostInstall)
		}
	}
	return mux
}

// Handler serves Path and everything below it.
func (m *Module) Handler() http.Handler { return logSlowRequests(markStaleAnswers(m.handler)) }

// StartWarmUp reads the workspaces people opened last before this API says
// it is ready (httpapi/observability_warmup.go); the returned func reports
// whether it may.
func (m *Module) StartWarmUp(ctx context.Context) func() bool { return m.handler.StartWarmUp(ctx) }

// Migrate creates the module's tables (schema "observability"). Every
// statement is idempotent; replicas take turns under one advisory lock.
func (m *Module) Migrate(ctx context.Context) error {
	return Migrate(ctx, m.db)
}

// Migrate runs artemis.AllSchema in one transaction under migrationLock.
func Migrate(ctx context.Context, db *sql.DB) error {
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, "SELECT pg_advisory_xact_lock($1)", migrationLock); err != nil {
		return err
	}
	for _, statement := range artemis.AllSchema() {
		if _, err := tx.ExecContext(ctx, statement); err != nil {
			return fmt.Errorf("observability schema: %w", err)
		}
	}
	return tx.Commit()
}

// Run starts the background jobs and returns at once. Monitors, security
// signals and the security history each run on exactly one replica (a Postgres session lock), so two
// API replicas never evaluate, store or notify twice. Only the control plane
// notifies: a read-only copy evaluating the same monitors would repeat it.
func (m *Module) Run(ctx context.Context) {
	logFailure := func(ctx context.Context, message string, err error) {
		slog.WarnContext(ctx, message, slog.String("cause", err.Error()))
	}
	monitors := artemis.NewMonitorRunner(m.store, artemis.NewService(&lazyArtemisQuerier{secret: m.env}).WithExploits(artemis.NewAdvisoryReader(nil, m.store)), logFailure)
	siem := artemis.NewSiemRunner(m.store, artemis.NewService(&lazyArtemisQuerier{secret: m.env}), logFailure)
	if ControlPlane(m.env) {
		notifier := m.notifier(logFailure)
		monitors.WithNotifier(notifier)
		go RunWithLease(ctx, m.db, notifyLease, "observability notifications", notifier.Run)
	}
	go RunWithLease(ctx, m.db, monitorLease, "observability monitors", monitors.Run)
	go RunWithLease(ctx, m.db, siemLease, "observability security signals", siem.Run)
	if rules := artemis.NewSiemRuleRunner(m.store, artemis.NewService(&lazyArtemisQuerier{secret: m.env}).WithExploits(artemis.NewAdvisoryReader(nil, m.store)), logFailure).WithAzure(m.azure, m.store); rules != nil {
		go RunWithLease(ctx, m.db, siemRuleLease, "observability detection rules", rules.Run)
	}
	history := artemis.NewSecurityHistoryRunner(m.store, artemis.NewService(&lazyArtemisQuerier{secret: m.env}), logFailure)
	go RunWithLease(ctx, m.db, historyLease, "observability security history", history.Run)
	if m.azure.Writes() {
		go RunWithLease(ctx, m.db, azureLease, "observability azure collector", func(ctx context.Context) { m.azure.RunCollector(ctx, m.store) })
	}
}

// ControlPlane reports whether this instance serves agents and the hub.
// On unless ARTEMIS_OBSERVABILITY_CONTROL_PLANE is exactly "false": a second
// instance that only reads (a replica of another's data) switches it off.
func ControlPlane(env func(string) string) bool {
	return strings.TrimSpace(env("ARTEMIS_OBSERVABILITY_CONTROL_PLANE")) != "false"
}

// leaseRetry is how long a replica without the lease waits before asking
// again, and how often the holder checks its connection.
const leaseRetry = 30 * time.Second

// RunWithLease runs job only while this process holds the session advisory
// lock key on a dedicated connection. A lost connection loses the lock in
// Postgres, so the job is cancelled and another replica may take over.
func RunWithLease(ctx context.Context, db *sql.DB, key int64, name string, job func(context.Context)) {
	runWithLease(ctx, db, key, name, leaseRetry, job)
}

func runWithLease(ctx context.Context, db *sql.DB, key int64, name string, retry time.Duration, job func(context.Context)) {
	for ctx.Err() == nil {
		held, release := tryLease(ctx, db, key)
		if held == nil {
			wait(ctx, retry)
			continue
		}
		slog.InfoContext(ctx, "lease acquired", slog.String("job", name))
		jobCtx, cancel := context.WithCancel(ctx)
		done := make(chan struct{})
		go func() { defer close(done); job(jobCtx) }()
		for jobCtx.Err() == nil {
			select {
			case <-done:
				cancel()
			case <-time.After(retry):
				// Never the job's context: a cancelled query makes the driver
				// drop the connection, and with it the lock, mid-handover.
				pingCtx, stop := context.WithTimeout(context.Background(), 5*time.Second)
				err := held.PingContext(pingCtx)
				stop()
				if err != nil {
					slog.WarnContext(ctx, "lease lost", slog.String("job", name), slog.String("cause", err.Error()))
					cancel()
				}
			}
		}
		<-done
		cancel()
		release()
	}
}

func tryLease(_ context.Context, db *sql.DB, key int64) (*sql.Conn, func()) {
	// The lock lives as long as this session, so nothing that can be
	// cancelled from outside touches it.
	ctx, stop := context.WithTimeout(context.Background(), 5*time.Second)
	defer stop()
	conn, err := db.Conn(ctx)
	if err != nil {
		return nil, nil
	}
	var got bool
	if err := conn.QueryRowContext(ctx, "SELECT pg_try_advisory_lock($1)", key).Scan(&got); err != nil || !got {
		_ = conn.Close()
		return nil, nil
	}
	return conn, func() {
		unlockCtx, stop := context.WithTimeout(context.Background(), 5*time.Second)
		defer stop()
		if _, err := conn.ExecContext(unlockCtx, "SELECT pg_advisory_unlock($1)", key); err != nil {
			slog.Warn("lease unlock failed", slog.String("cause", err.Error()))
		}
		_ = conn.Close()
	}
}

func wait(ctx context.Context, d time.Duration) {
	select {
	case <-ctx.Done():
	case <-time.After(d):
	}
}

// wireMobileSymbols turns on what reads mobile crash stacks (moved from
// Artemis Insight in plan step S6): R8 mappings and dSYMs from each build's
// pipeline artifacts in git, or from what the SDK's build tooling uploaded,
// kept under ARTEMIS_MOBILE_SYMBOLS_DIR (a volume; "" keeps none). The SDKs
// are served from the same git. Read with ARTEMIS_MOBILE_TFS_PAT (or its
// _FILE); without it stacks stay as sent and the SDK paths answer 502.
//
//	ARTEMIS_MOBILE_TFS_BASE_URL   default https://tfs.example.com/tfs
//	ARTEMIS_MOBILE_R8_PROJECTS    "app=Collection/Project,…", overrides the per-project setting
//	ARTEMIS_SDK_FEED_URL, ARTEMIS_SDK_IOS_GIT_URL   override where the SDKs are read
func (m *Module) wireMobileSymbols(metrics *artemis.Service) {
	base := strings.TrimRight(strings.TrimSpace(m.env("ARTEMIS_MOBILE_TFS_BASE_URL")), "/")
	if base == "" {
		base = "https://tfs.example.com/tfs"
	}
	token := func() string { return strings.TrimSpace(m.secret("ARTEMIS_MOBILE_TFS_PAT")) }
	mappings := artemis.NewTFSMappings(base, strings.TrimSpace(m.env("ARTEMIS_MOBILE_R8_PROJECTS")), token,
		&http.Client{Timeout: 4 * time.Minute}).WithUploads(strings.TrimSpace(m.env("ARTEMIS_MOBILE_SYMBOLS_DIR")))
	metrics.WithMobileMappings(mappings.WithProjectLookup(func(ctx context.Context, app string) string {
		return metrics.MobileSettingsOf(ctx, app).R8Project
	}))
	m.symbols = httpapi.NewMobileSymbolsHandler(m.store, mappings)
	feed := strings.TrimSpace(m.env("ARTEMIS_SDK_FEED_URL"))
	if feed == "" {
		feed = base + "/_packaging/artemis/maven/v1"
	}
	git := strings.TrimSpace(m.env("ARTEMIS_SDK_IOS_GIT_URL"))
	if git == "" {
		git = base + "/observability/_git/artemis-mobile-ios"
	}
	m.sdk = httpapi.NewSDKMirrorHandler(httpapi.SDKMirrorConfig{FeedURL: feed, GitURL: git, Token: token})
}

// wireAzure reads Azure for the workspaces' checked resources (2026-12-16):
// the catalog administrators check from, and with a write address the
// one-minute collector (one replica, under azureLease).
//
//	OBSERVABILITY_AZURE_TENANT_ID, _CLIENT_ID, _CLIENT_SECRET (or _FILE)   a read-only principal (Reader)
//	OBSERVABILITY_AZURE_WRITE_URL     the metric store's remote write; "" reads the catalog only
//	OBSERVABILITY_AZURE_WRITE_TOKEN   its bearer token (or _FILE)
func (m *Module) wireAzure() {
	m.azure = artemis.NewAzureMonitor(artemis.AzureMonitorConfig{
		TenantID: m.secret("OBSERVABILITY_AZURE_TENANT_ID"), ClientID: m.secret("OBSERVABILITY_AZURE_CLIENT_ID"),
		ClientSecret: m.secret("OBSERVABILITY_AZURE_CLIENT_SECRET"),
		WriteURL:     m.env("OBSERVABILITY_AZURE_WRITE_URL"), WriteToken: m.secret("OBSERVABILITY_AZURE_WRITE_TOKEN"),
	})
	if m.azure != nil {
		m.handler.WithAzure(m.store, m.azure)
		m.handler.WithAzureLogs(artemis.NewAzureLogs(m.azure))
	} else {
		m.handler.WithAzure(m.store, nil)
	}
}

// wireSynthetics reads Gatus for Uptime Checks (phase 17.1): the managed
// sites (ARTEMIS_GATUS_URLS, "<location>=<url>,…") and the teams' Gatus
// registered by administrators, whose tokens are sealed with ENCRYPTION_KEY.
// Targets of checks and Gatus URLs pass ARTEMIS_SYNTHETICS_ALLOWED_HOSTS
// (domain suffixes); hosts under ARTEMIS_SYNTHETICS_DIRECT_HOSTS are probed
// without the proxy.
func (m *Module) wireSynthetics(metrics *artemis.Service) {
	if key := strings.TrimSpace(m.secret("ENCRYPTION_KEY")); key != "" {
		if box, err := secretbox.New(key); err == nil {
			m.store.WithSecretBox(box)
		} else {
			slog.Warn("observability: ENCRYPTION_KEY unusable; connected Gatus cannot carry a token", slog.String("cause", err.Error()))
		}
	}
	metrics.WithGatus(artemis.NewGatusReader(m.env("ARTEMIS_GATUS_URLS"), m.store.GatusSources))
	m.handler.WithSynthetics(m.store, artemis.NewTargetPolicy(m.env("ARTEMIS_SYNTHETICS_ALLOWED_HOSTS"), m.env("ARTEMIS_SYNTHETICS_DIRECT_HOSTS")))
	m.handler.WithManagedDatabases(m.store)
}
