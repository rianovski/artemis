package artemis

import (
	"bufio"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"math/big"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
	"artemis-insight/internal/secretbox"
)

// fakeReceivers answers as Slack, Telegram, PagerDuty and a webhook would.
type fakeReceivers struct {
	mu   sync.Mutex
	got  map[string][]map[string]any
	fail map[string]int
}

func (f *fakeReceivers) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	defer f.mu.Unlock()
	where := r.Header.Get("X-Test-Host") + r.URL.Path
	if f.fail[where] > 0 {
		f.fail[where]--
		w.WriteHeader(http.StatusBadRequest)
		_, _ = io.WriteString(w, `{"ok":false,"description":"Bad Request: chat not found"}`)
		return
	}
	var body map[string]any
	if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	f.got[where] = append(f.got[where], body)
}

// reroute sends every request to one test server, noting the host it was for.
func reroute(server *httptest.Server) *http.Client {
	return &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		r = r.Clone(r.Context())
		r.Header.Set("X-Test-Host", r.URL.Host)
		r.URL.Scheme, r.URL.Host = "http", strings.TrimPrefix(server.URL, "http://")
		return http.DefaultTransport.RoundTrip(r)
	})}
}

type fakeMailServer struct {
	mu       sync.Mutex
	messages []string
	rcpt     []string
	login    string
}

func (f *fakeMailServer) serve(conn net.Conn, config *tls.Config) {
	defer conn.Close()
	in := bufio.NewReader(conn)
	say := func(line string) { _, _ = io.WriteString(conn, line+"\r\n") }
	read := func() string { line, _ := in.ReadString('\n'); return strings.TrimSpace(line) }
	say("220 mail.test")
	encrypted := false
	for {
		line := read()
		switch command := strings.ToUpper(line); {
		case line == "":
			return
		case strings.HasPrefix(command, "EHLO"):
			say("250-mail.test")
			if encrypted {
				say("250 AUTH LOGIN XOAUTH2")
			} else {
				say("250 STARTTLS")
			}
		case command == "STARTTLS":
			say("220 go")
			secure := tls.Server(conn, config)
			if secure.Handshake() != nil {
				return
			}
			conn, in, encrypted = secure, bufio.NewReader(secure), true
		case command == "AUTH LOGIN":
			say("334 " + base64.StdEncoding.EncodeToString([]byte("Username:")))
			user, _ := base64.StdEncoding.DecodeString(read())
			say("334 " + base64.StdEncoding.EncodeToString([]byte("Password:")))
			password, _ := base64.StdEncoding.DecodeString(read())
			f.mu.Lock()
			f.login = string(user) + ":" + string(password)
			f.mu.Unlock()
			say("235 ok")
		case strings.HasPrefix(command, "RCPT"):
			f.mu.Lock()
			f.rcpt = append(f.rcpt, line)
			f.mu.Unlock()
			say("250 ok")
		case command == "DATA":
			say("354 go")
			var message strings.Builder
			for {
				text, err := in.ReadString('\n')
				if err != nil || text == ".\r\n" {
					break
				}
				message.WriteString(text)
			}
			f.mu.Lock()
			f.messages = append(f.messages, message.String())
			f.mu.Unlock()
			say("250 ok")
		case command == "QUIT":
			say("221 bye")
			return
		default:
			say("250 ok")
		}
	}
}

func startMailServer(t *testing.T) (*fakeMailServer, NotifySMTP) {
	t.Helper()
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	template := &x509.Certificate{SerialNumber: big.NewInt(1), IPAddresses: []net.IP{net.ParseIP("127.0.0.1")}, NotBefore: time.Now().Add(-time.Hour), NotAfter: time.Now().Add(time.Hour), IsCA: true, BasicConstraintsValid: true}
	der, err := x509.CreateCertificate(rand.Reader, template, template, key.Public(), key)
	if err != nil {
		t.Fatal(err)
	}
	cert, _ := x509.ParseCertificate(der)
	roots := x509.NewCertPool()
	roots.AddCert(cert)
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	server := &fakeMailServer{}
	go func() {
		for {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			go server.serve(conn, &tls.Config{Certificates: []tls.Certificate{{Certificate: [][]byte{der}, PrivateKey: key}}})
		}
	}()
	host, port, _ := net.SplitHostPort(listener.Addr().String())
	return server, NotifySMTP{Host: host, Port: port, Username: "relay", Password: "pw", From: "Artemis <artemis@example.com>", TLS: "starttls", Roots: roots}
}

func TestIntegrationEveryChannelReceivesItsAlerts(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	ctx := context.Background()
	box, err := secretbox.New(base64.StdEncoding.EncodeToString(make([]byte, 32)))
	if err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	store.WithSecretBox(box)
	w := Workspace{Cluster: "channels-test", Project: "shop"}
	const team = "channels-test-team"
	clean := func() {
		for _, q := range []string{
			"DELETE FROM observability.observability_notify_outbox WHERE cluster = 'channels-test'",
			"DELETE FROM observability.observability_monitors WHERE cluster = 'channels-test'",
			"DELETE FROM observability.observability_notify_channels WHERE name LIKE 'channels-test %'",
			"DELETE FROM observability.observability_notify_settings",
			"DELETE FROM observability.observability_workspaces WHERE id IN (SELECT workspace_id FROM observability.observability_projects WHERE cluster = 'channels-test')",
		} {
			_, _ = db.ExecContext(ctx, q)
		}
	}
	if err := store.SetGrant(ctx, team, w, true, "ana"); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(clean)

	receivers := &fakeReceivers{got: map[string][]map[string]any{}, fail: map[string]int{}}
	web := httptest.NewServer(receivers)
	t.Cleanup(web.Close)
	mailServer, relay := startMailServer(t)

	save := func(kind, target, secret string, all bool) NotifyChannel {
		t.Helper()
		c, err := store.SaveNotifyChannel(ctx, 0, NotifyChannelInput{Name: "channels-test " + kind, Kind: kind, Target: target, Secret: secret, Teams: []string{team}, AllAlerts: all, Enabled: true}, "ana")
		if err != nil {
			t.Fatalf("%s: %v", kind, err)
		}
		return c
	}
	slack := save(NotifySlack, "", testSlackURL, true)
	email := save(NotifyEmail, "ana@example.com, budi@example.com", "", true)
	telegram := save(NotifyTelegram, "-100123", testTelegramToken, true)
	pager := save(NotifyPagerDuty, "eu", testPagerDutyKey, false)
	hook := save(NotifyWebhookTo, "", "https://receiver.example.com/hook", true)

	// Secrets are sealed, never listed, and kept when a change leaves them out.
	var raw string
	if err := db.QueryRowContext(ctx, "SELECT secret FROM observability.observability_notify_channels WHERE id = $1", telegram.ID).Scan(&raw); err != nil || raw == "" || strings.Contains(raw, testTelegramToken) {
		t.Fatalf("stored secret = %q, %v", raw, err)
	}
	list, err := store.NotifyChannels(ctx)
	if encoded, _ := json.Marshal(list); err != nil || strings.Contains(string(encoded), testTelegramToken) || strings.Contains(string(encoded), "/services/") {
		t.Fatalf("list = %s, %v", encoded, err)
	}
	if _, err := store.SaveNotifyChannel(ctx, telegram.ID, NotifyChannelInput{Name: "channels-test telegram", Kind: NotifyTelegram, Target: "-100999", Teams: []string{team}, AllAlerts: true, Enabled: true}, "ana"); err != nil {
		t.Fatal(err)
	}
	if _, secret, err := store.NotifyChannelSecret(ctx, telegram.ID); err != nil || secret.Value != testTelegramToken {
		t.Fatalf("after a change: %v", err)
	}

	n := &Notifier{Store: store, Env: func(string) string { return "true" }, ChannelClient: reroute(web), SMTP: func() NotifySMTP { return relay }}
	// A test works before the switch is on.
	if err := n.TestNotifyChannel(ctx, pager.ID); err != nil {
		t.Fatal(err)
	}
	pd := "events.eu.pagerduty.com/v2/enqueue"
	if events := receivers.got[pd]; len(events) != 2 || events[0]["event_action"] != "trigger" || events[1]["event_action"] != "resolve" || events[0]["dedup_key"] != events[1]["dedup_key"] {
		t.Fatalf("PagerDuty test = %v", events)
	}
	receivers.got[pd] = nil
	if _, err := store.SetNotifyEnabled(ctx, true, "ana"); err != nil {
		t.Fatal(err)
	}

	usual, err := store.SaveMonitor(ctx, w, Monitor{Name: "Errors", Template: "service_error_rate", Critical: 10, Enabled: true}, "ana")
	if err != nil {
		t.Fatal(err)
	}
	usual.workspace = w
	n.OnEvents(ctx, *usual, []MonitorEvent{notifyTestEvent(MonitorCritical)})
	n.Drain(ctx)
	tg := "api.telegram.org/bot" + testTelegramToken + "/sendMessage"
	for _, where := range []string{"hooks.slack.com/services/T0/B0/xyz", tg, "receiver.example.com/hook"} {
		if len(receivers.got[where]) != 1 {
			t.Errorf("%s got %v", where, receivers.got[where])
		}
	}
	if m := receivers.got[tg]; len(m) == 1 && m[0]["chat_id"] != "-100999" {
		t.Errorf("telegram = %v", m[0])
	}
	if len(mailServer.messages) != 1 || len(mailServer.rcpt) != 2 || mailServer.login != "relay:pw" || !strings.Contains(mailServer.messages[0], "Subject: Critical: Errors, orders") {
		t.Errorf("mail: %d messages, %v, login %q", len(mailServer.messages), mailServer.rcpt, mailServer.login)
	}
	if len(receivers.got[pd]) != 0 {
		t.Error("a channel that only chosen monitors use got an unchosen alert")
	}

	// A monitor that chooses PagerDuty sends there alone, and each change
	// reaches it even within the window that holds back repeats.
	chosen, err := store.SaveMonitor(ctx, w, Monitor{Name: "Payments", Template: "service_error_rate", Critical: 10, Enabled: true, Channels: []int64{pager.ID}}, "ana")
	if err != nil || len(chosen.Channels) != 1 {
		t.Fatalf("%+v, %v", chosen, err)
	}
	chosen.workspace = w
	step := func(from, to string, minute int) {
		e := notifyTestEvent(to)
		e.From, e.At = from, e.At.Add(time.Duration(minute)*time.Minute)
		n.OnEvents(ctx, *chosen, []MonitorEvent{e})
		n.Drain(ctx)
	}
	step(MonitorOK, MonitorCritical, 1)
	step(MonitorCritical, MonitorOK, 2)
	step(MonitorOK, MonitorCritical, 3)
	actions := []string{}
	for _, e := range receivers.got[pd] {
		actions = append(actions, e["event_action"].(string))
	}
	if strings.Join(actions, " ") != "trigger resolve trigger" || len(receivers.got[tg]) != 1 {
		t.Errorf("PagerDuty got %v, Telegram %d", actions, len(receivers.got[tg]))
	}
	// An alert that failed is not tried again once the group's end was written.
	receivers.fail[pd] = 1
	step(MonitorCritical, MonitorOK, 4)
	step(MonitorOK, MonitorCritical, 5)
	if _, err := db.ExecContext(ctx, "UPDATE observability.observability_notify_outbox SET claimed_at = NULL WHERE cluster = 'channels-test'"); err != nil {
		t.Fatal(err)
	}
	before := len(receivers.got[pd])
	n.Drain(ctx)
	if len(receivers.got[pd]) != before {
		t.Error("a replaced PagerDuty change was sent late")
	}

	// Saving without channels keeps the choice; an unknown channel is refused.
	kept, err := store.SaveMonitor(ctx, w, Monitor{ID: chosen.ID, Name: "Payments", Template: "service_error_rate", Critical: 20, Enabled: true}, "ana")
	if err != nil || len(kept.Channels) != 1 {
		t.Fatalf("kept = %+v, %v", kept, err)
	}
	if _, err := store.SaveMonitor(ctx, w, Monitor{Name: "x", Template: "service_error_rate", Critical: 10, Channels: []int64{hook.ID + 1000}}, "ana"); !errors.Is(err, ErrInvalidMonitor) {
		t.Fatalf("an unknown channel: %v", err)
	}
	options, err := store.NotifyChannelsFor(ctx, w)
	if err != nil || len(options) != 5 {
		t.Fatalf("options = %+v, %v", options, err)
	}

	// A refusal is recorded with its reason, without the token.
	receivers.fail[tg] = 1
	if err := n.TestNotifyChannel(ctx, telegram.ID); err == nil || err.Error() != "Telegram answered 400: Bad Request: chat not found" {
		t.Errorf("refusal = %v", err)
	}
	for _, id := range []int64{slack.ID, email.ID} {
		if err := store.DeleteNotifyChannel(ctx, id, "ana"); err != nil {
			t.Fatal(err)
		}
	}
	if err := store.DeleteNotifyChannel(ctx, slack.ID, "ana"); !errors.Is(err, ErrNotifyChannelNotFound) {
		t.Fatalf("a second delete: %v", err)
	}
}
