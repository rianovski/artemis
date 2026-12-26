package artemis

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"sort"
	"strings"
	"sync"
	"time"
	"unicode"

	"artemis-insight/internal/observability/integrationheader"
)

// Monitor notifications: the team's Microsoft Teams chat (phase 14.4) and the
// channels administrators make (notify_channels.go).
//
// Nothing is sent unless two independent locks are open at the moment of the
// send: the administrator's switch (observability_notify_settings, off until
// someone turns it on) and OBSERVABILITY_NOTIFY_ENABLED, read through the
// secret store on every check, where only the exact text "true" counts. Both
// are checked when an event becomes an outbox row (a row is "pending" only if
// both were open, otherwise "held") and again immediately before every HTTP
// call. Held rows are never sent, also not after the locks open.

// NotifyEnv names the server-side lock.
const NotifyEnv = "OBSERVABILITY_NOTIFY_ENABLED"

// NotifyWebhookEnv names the webhook alerts are posted to; unset or "off"
// sends nothing.
const NotifyWebhookEnv = "OBSERVABILITY_NOTIFY_WEBHOOK_URL"

// NotifySecretEnv names the secret that webhook expects in its header.
const NotifySecretEnv = "OBSERVABILITY_NOTIFY_WEBHOOK_SECRET"

// NotifyPublicURLEnv is where this app is served (e.g. https://insight.example.com);
// a message links to the workspace's Monitors page there.
const NotifyPublicURLEnv = "ARTEMIS_PUBLIC_URL"

// Outbox statuses.
const (
	NotifyHeld    = "held"
	NotifyPending = "pending"
	NotifySent    = "sent"
	NotifyFailed  = "failed"
	// NotifySilenced: a silence covered it (silences.go); never sent.
	NotifySilenced = "silenced"
)

// NotifyGroup is the channel of a notification: the team's group chat.
const NotifyGroup = "group"

const (
	notifyMaxAttempts  = 3
	notifyDedupeWindow = 10 * time.Minute
	notifyStaleAfter   = 15 * time.Minute
	notifyLease        = 2 * time.Minute
	notifyKeptFor      = 30 * 24 * time.Hour
	notifyBatch        = 20
	notifyListLimit    = 100
)

var errNotifyLocked = errors.New("artemis: notifications are switched off")

// NotifyServerEnabled is the server-side lock: true only for the exact text "true".
func NotifyServerEnabled(read func(name string) string) bool {
	return read != nil && read(NotifyEnv) == "true"
}

// NotifyWebhook resolves OBSERVABILITY_NOTIFY_WEBHOOK_URL to the URL to post to, "" for none.
func NotifyWebhook(configured string) string {
	configured = strings.TrimSpace(configured)
	if strings.EqualFold(configured, "off") {
		return ""
	}
	return configured
}

// NotifySettings is the administrator's switch. No row means off.
type NotifySettings struct {
	Enabled   bool       `json:"enabled"`
	Revision  int64      `json:"revision"`
	UpdatedBy string     `json:"updated_by"`
	UpdatedAt *time.Time `json:"updated_at"`
}

// NotifyRoute is where one web team's alerts go.
type NotifyRoute struct {
	TeamID    string     `json:"team_id"`
	ChatID    string     `json:"chat_id"`
	UpdatedBy string     `json:"updated_by"`
	UpdatedAt *time.Time `json:"updated_at,omitempty"`
}

// ErrInvalidNotifyRoute carries the reason in its message.
var ErrInvalidNotifyRoute = errors.New("artemis: invalid notification route")

// Validate checks a route: a team and a Teams chat id without spaces.
func (r NotifyRoute) Validate() error {
	team := strings.TrimSpace(r.TeamID)
	if team == "" || len(team) > 64 || strings.ContainsAny(team, ", ") {
		return fmt.Errorf("%w: choose a team", ErrInvalidNotifyRoute)
	}
	chat := strings.TrimSpace(r.ChatID)
	if chat == "" || len(chat) > 512 {
		return fmt.Errorf("%w: the Teams chat id is required", ErrInvalidNotifyRoute)
	}
	for _, c := range chat {
		if unicode.IsSpace(c) || unicode.IsControl(c) {
			return fmt.Errorf("%w: the Teams chat id cannot contain spaces", ErrInvalidNotifyRoute)
		}
	}
	return nil
}

// NotifyOutboxRow is one message to one recipient: held (would have been
// sent), pending, sent or failed.
type NotifyOutboxRow struct {
	ID        int64  `json:"id"`
	EventID   string `json:"event_id"`
	MonitorID int64  `json:"monitor_id"`
	Monitor   string `json:"monitor"`
	Group     string `json:"group"`
	Cluster   string `json:"cluster"`
	Project   string `json:"project"`
	Team      string `json:"team"`
	// Channel is its kind; ChannelID is 0 for the team's Teams chat.
	Channel     string     `json:"channel"`
	ChannelID   int64      `json:"channel_id"`
	ChannelName string     `json:"channel_name"`
	Severity    string     `json:"severity"`
	Title       string     `json:"title"`
	Body        string     `json:"body"`
	Status      string     `json:"status"`
	Attempts    int        `json:"attempts"`
	LastError   string     `json:"last_error"`
	CreatedAt   time.Time  `json:"created_at"`
	SentAt      *time.Time `json:"sent_at"`

	// Recipient is the team's Teams chat id; it is not listed on the page and
	// never logged.
	Recipient string `json:"-"`
	DedupeKey string `json:"-"`
}

// NotifyStore is what the notifier keeps; SQLAdapter is the real one.
type NotifyStore interface {
	NotifySettings(ctx context.Context) (NotifySettings, error)
	WorkspaceTeams(ctx context.Context, w Workspace) ([]string, error)
	NotifyRoutes(ctx context.Context) ([]NotifyRoute, error)
	NotifyChannels(ctx context.Context) ([]NotifyChannel, error)
	NotifyChannelSecret(ctx context.Context, id int64) (NotifyChannel, NotifySecret, error)
	Silences(ctx context.Context, w Workspace) ([]Silence, error)
	SilencedStillFiring(ctx context.Context, now time.Time) (map[int64][]MonitorEvent, []Monitor, error)
	UnheardAlerts(ctx context.Context, monitor int64, group string) (map[string]bool, error)
	PruneSilences(ctx context.Context, before time.Time) error
	EnqueueNotifications(ctx context.Context, rows []NotifyOutboxRow, dedupeSince time.Time) error
	ClaimPendingNotifications(ctx context.Context, now time.Time, limit int) ([]NotifyOutboxRow, error)
	FinishNotification(ctx context.Context, id int64, sent bool, reason string) error
	ExpirePendingNotifications(ctx context.Context, before time.Time) error
	PruneNotifications(ctx context.Context, before time.Time) error
}

// Notifier turns monitor changes into outbox rows and sends the pending ones.
type Notifier struct {
	Store NotifyStore
	// Env reads the server-side lock (the secret store).
	Env     func(name string) string
	Webhook func() string
	Secret  func() string
	Client  *http.Client
	// ChannelClient posts to channels (nil: notifyChannelClient); SMTP is the
	// server's mail relay.
	ChannelClient *http.Client
	SMTP          func() NotifySMTP
	Every         time.Duration
	Log           func(ctx context.Context, message string, err error)
	Now           func() time.Time
}

func (n *Notifier) clock() time.Time {
	if n.Now != nil {
		return n.Now()
	}
	return time.Now()
}

func (n *Notifier) logf(ctx context.Context, message string, err error) {
	if n.Log != nil {
		n.Log(ctx, message, err)
	}
}

// switchOn reads the administrator's switch. A switch that cannot be read is off.
func (n *Notifier) switchOn(ctx context.Context) bool {
	if n.Store == nil {
		return false
	}
	settings, err := n.Store.NotifySettings(ctx)
	return err == nil && settings.Enabled
}

// unlocked is true only when both locks are open right now.
func (n *Notifier) unlocked(ctx context.Context) bool {
	return NotifyServerEnabled(n.Env) && n.switchOn(ctx)
}

// notifySeverity is what a status change announces: "warn", "critical",
// "resolved", or "" for changes nobody is told about (no data, or getting better
// while still bad).
func notifySeverity(e MonitorEvent) string {
	bad := func(s string) bool { return s == MonitorWarn || s == MonitorCritical }
	switch {
	case e.To == MonitorCritical:
		return MonitorCritical
	case e.To == MonitorWarn && e.From != MonitorCritical:
		return MonitorWarn
	case e.To == MonitorOK && bad(e.From):
		return "resolved"
	}
	return ""
}

func hashText(parts ...string) string {
	sum := sha256.Sum256([]byte(strings.Join(parts, "\x1f")))
	return hex.EncodeToString(sum[:])
}

func notifyValueText(unit string, v float64) string {
	prec := 1
	if unit == "count" || unit == "failing" {
		prec = 0
	}
	text := fmt.Sprintf("%.*f", prec, v)
	switch unit {
	case "percent":
		return text + "%"
	case "ms":
		return text + " ms"
	case "minutes":
		return text + " min"
	case "seconds":
		return text + " s"
	case "times":
		return text + "x"
	case "per second":
		return text + "/s"
	}
	return text
}

// NotifyLink is the Monitors page of a workspace, under ARTEMIS_PUBLIC_URL
// when it is set.
func NotifyLink(w Workspace) string {
	base := strings.TrimRight(strings.TrimSpace(os.Getenv(NotifyPublicURLEnv)), "/")
	return base + "/observability?ws=" + url.QueryEscape(w.Key()) + "&view=monitors"
}

// BuildNotification writes the message for a change: plain English naming the
// workspace, the monitor, the group, the value and the threshold.
func BuildNotification(m Monitor, t MonitorTemplate, e MonitorEvent, severity string) (title, body string) {
	w := m.workspace
	group := clip(e.Group, 200)
	name := clip(m.Name, 120)
	label := map[string]string{MonitorWarn: "Warning", MonitorCritical: "Critical", "resolved": "Resolved"}[severity]
	title = clip(fmt.Sprintf("%s: %s, %s", label, name, group), 280)
	value := "no reading"
	if e.Value != nil {
		value = notifyValueText(t.Unit, *e.Value)
	}
	var threshold string
	switch severity {
	case MonitorCritical:
		threshold = "critical at " + notifyValueText(t.Unit, m.Critical)
	case MonitorWarn:
		if m.Warn != nil {
			threshold = "warning at " + notifyValueText(t.Unit, *m.Warn)
		}
	case "resolved":
		threshold = "back below its threshold"
	}
	lines := []string{
		"Workspace: " + w.Key(),
		fmt.Sprintf("Monitor: %s (%s)", name, t.Label),
		fmt.Sprintf("%s: %s", capitalize(t.GroupedBy), group),
		"Value: " + value,
	}
	if threshold != "" {
		lines[len(lines)-1] += " (" + threshold + ")"
	}
	lines = append(lines, "Open: "+NotifyLink(w))
	return title, clip(strings.Join(lines, "\n"), 1500)
}

func capitalize(s string) string {
	if s == "" {
		return s
	}
	return strings.ToUpper(s[:1]) + s[1:]
}

// OnEvents is called by the monitor runner with the changes of one evaluation.
// It only writes outbox rows: held while either lock is closed, pending while
// both are open, silenced while a silence covers the group.
func (n *Notifier) OnEvents(ctx context.Context, m Monitor, events []MonitorEvent) {
	n.announce(ctx, m, events, false)
}

// ReleaseSilenced announces what is still wrong once nothing silences it any more.
func (n *Notifier) ReleaseSilenced(ctx context.Context) {
	if n.Store == nil {
		return
	}
	events, monitors, err := n.Store.SilencedStillFiring(ctx, n.clock())
	if err != nil {
		n.logf(ctx, "observability notify: after silences", err)
		return
	}
	for _, m := range monitors {
		n.announce(ctx, m, events[m.ID], true)
	}
}

// announce writes the outbox rows of some changes. With released they are
// groups whose alert was silenced: those still silenced are left alone.
func (n *Notifier) announce(ctx context.Context, m Monitor, events []MonitorEvent, released bool) {
	if n.Store == nil || len(events) == 0 {
		return
	}
	t, ok := monitorTemplate(m.Template)
	if !ok {
		return
	}
	silences, err := n.Store.Silences(ctx, m.workspace)
	if err != nil {
		// An alert too many is better than one nobody hears of.
		n.logf(ctx, "observability notify: silences", err)
	}
	now := n.clock()
	var wanted []MonitorEvent
	for _, e := range events {
		if notifySeverity(e) != "" && (!released || (err == nil && silencedBy(silences, m, e.Labels, now) == nil)) {
			wanted = append(wanted, e)
		}
	}
	if len(wanted) == 0 {
		return
	}
	teams, err := n.Store.WorkspaceTeams(ctx, m.workspace)
	if err != nil {
		n.logf(ctx, "observability notify: teams", err)
		return
	}
	routeList, err := n.Store.NotifyRoutes(ctx)
	if err != nil {
		n.logf(ctx, "observability notify: routes", err)
		return
	}
	channels, err := n.Store.NotifyChannels(ctx)
	if err != nil {
		// The Teams chats still get theirs.
		n.logf(ctx, "observability notify: channels", err)
	}
	targets := notifyTargets(m.Channels, teams, routeList, channels)
	status := NotifyHeld
	if n.unlocked(ctx) {
		status = NotifyPending
	}
	var rows []NotifyOutboxRow
	for _, e := range wanted {
		severity := notifySeverity(e)
		title, body := BuildNotification(m, t, e, severity)
		if released {
			body = "Still wrong after a silence ended.\n" + body
		}
		silence := silencedBy(silences, m, e.Labels, now)
		// Whoever heard of the alert hears of its end, also during a silence;
		// whoever did not, does not.
		var unheard map[string]bool
		if severity == "resolved" {
			if unheard, err = n.Store.UnheardAlerts(ctx, m.ID, clip(e.Group, 200)); err != nil {
				n.logf(ctx, "observability notify: unheard alerts", err)
			}
		}
		eventID := hashText(fmt.Sprint(m.ID), e.Group, e.At.UTC().Format(time.RFC3339Nano))[:32]
		for _, to := range targets {
			key := []string{fmt.Sprint(m.ID), e.Group, to.team, to.kind, severity}
			if to.channelID != 0 {
				key = append(key, fmt.Sprint(to.channelID))
			}
			// PagerDuty must see every change: a second alert held back as a
			// repeat would leave its incident resolved. It groups them itself.
			if to.kind == NotifyPagerDuty {
				key = append(key, eventID)
			}
			rowStatus, reason := status, ""
			switch {
			case severity == "resolved" && unheard[to.key()]:
				rowStatus, reason = NotifySilenced, "its alert was silenced"
			case severity != "resolved" && silence != nil:
				rowStatus, reason = NotifySilenced, "silenced by "+silence.Name
			}
			rows = append(rows, NotifyOutboxRow{EventID: eventID, MonitorID: m.ID, Monitor: clip(m.Name, 120), Group: clip(e.Group, 200),
				Cluster: m.workspace.Cluster, Project: m.workspace.Project, Team: to.team, Channel: to.kind, ChannelID: to.channelID, ChannelName: to.channelName,
				Recipient: to.recipient, Severity: severity, Title: title, Body: body, Status: rowStatus, LastError: reason, DedupeKey: hashText(key...)})
		}
	}
	if len(rows) == 0 {
		return
	}
	if err := n.Store.EnqueueNotifications(ctx, rows, n.clock().Add(-notifyDedupeWindow)); err != nil {
		n.logf(ctx, "observability notify: enqueue", err)
	}
}

// Run sends pending rows every Every (30 seconds by default) until ctx ends.
func (n *Notifier) Run(ctx context.Context) {
	every := n.Every
	if every <= 0 {
		every = 30 * time.Second
	}
	ticker := time.NewTicker(every)
	defer ticker.Stop()
	var pruned time.Time
	for {
		n.ReleaseSilenced(ctx)
		n.Drain(ctx)
		if now := n.clock(); now.Sub(pruned) >= 24*time.Hour && n.Store != nil {
			pruned = now
			if err := n.Store.PruneNotifications(ctx, now.Add(-notifyKeptFor)); err != nil {
				n.logf(ctx, "observability notify: prune", err)
			}
			if err := n.Store.PruneSilences(ctx, now.Add(-silenceKeptFor)); err != nil {
				n.logf(ctx, "observability notify: prune silences", err)
			}
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

// Drain sends what is pending, if both locks are open. Rows that waited too
// long (the locks were closed) are failed, not sent late.
func (n *Notifier) Drain(ctx context.Context) {
	if n.Store == nil {
		return
	}
	now := n.clock()
	if err := n.Store.ExpirePendingNotifications(ctx, now.Add(-notifyStaleAfter)); err != nil {
		n.logf(ctx, "observability notify: expire", err)
	}
	if !n.unlocked(ctx) {
		return
	}
	rows, err := n.Store.ClaimPendingNotifications(ctx, now, notifyBatch)
	if err != nil {
		n.logf(ctx, "observability notify: claim", err)
		return
	}
	// One channel's messages go in order, so an end never overtakes its alert;
	// a slow channel does not hold up the others.
	sort.Slice(rows, func(i, j int) bool { return rows[i].ID < rows[j].ID })
	byChannel := map[int64][]NotifyOutboxRow{}
	for _, row := range rows {
		byChannel[row.ChannelID] = append(byChannel[row.ChannelID], row)
	}
	var wg sync.WaitGroup
	for _, rows := range byChannel {
		wg.Add(1)
		go func() {
			defer wg.Done()
			n.drainChannel(ctx, rows)
		}()
	}
	wg.Wait()
}

func (n *Notifier) drainChannel(ctx context.Context, rows []NotifyOutboxRow) {
	for _, row := range rows {
		err := n.deliver(ctx, row)
		if errors.Is(err, errNotifyLocked) {
			return
		}
		reason := ""
		if err != nil {
			reason = clipText(err.Error(), 300)
			n.logf(ctx, fmt.Sprintf("observability notify: send %d", row.ID), err)
		}
		if err := n.Store.FinishNotification(ctx, row.ID, reason == "", reason); err != nil {
			n.logf(ctx, "observability notify: record", err)
		}
	}
}

type notifyPayload struct {
	EventID   string `json:"event_id"`
	Channel   string `json:"channel"`
	ChatID    string `json:"chat_id,omitempty"`
	Severity  string `json:"severity"`
	Title     string `json:"title"`
	Text      string `json:"text"`
	URL       string `json:"url"`
	Workspace string `json:"workspace"`
	Monitor   string `json:"monitor"`
	Group     string `json:"group"`
	Team      string `json:"team"`

	// incidentKey is the same for every message about one group of one monitor.
	incidentKey string
}

func (n *Notifier) deliver(ctx context.Context, row NotifyOutboxRow) error {
	if row.Status != NotifyPending {
		return errors.New("artemis: only pending rows are sent")
	}
	w := Workspace{Cluster: row.Cluster, Project: row.Project}
	payload := notifyPayload{EventID: row.EventID, Channel: row.Channel, Severity: row.Severity, Title: row.Title, Text: row.Body,
		URL: NotifyLink(w), Workspace: w.Key(), Monitor: row.Monitor, Group: row.Group, Team: row.Team,
		incidentKey: hashText(w.Key(), fmt.Sprint(row.MonitorID), row.Group)[:40]}
	if row.ChannelID != 0 {
		// Read now, so a channel changed or switched off meanwhile counts.
		channel, secret, err := n.Store.NotifyChannelSecret(ctx, row.ChannelID)
		switch {
		case errors.Is(err, ErrNotifyChannelNotFound):
			return errors.New("the channel was deleted")
		case err != nil:
			return err
		case !channel.Enabled:
			return errors.New("the channel is switched off")
		}
		return n.deliverChannel(ctx, channel, secret, payload, n.unlocked)
	}
	if row.Channel != NotifyGroup {
		return errors.New("artemis: unknown channel")
	}
	target, secret := "", ""
	if n.Webhook != nil {
		target = strings.TrimSpace(n.Webhook())
	}
	if n.Secret != nil {
		secret = strings.TrimSpace(n.Secret())
	}
	if target == "" || secret == "" {
		return errors.New("the Teams webhook is not set up on the server (" + NotifyWebhookEnv + " and " + NotifySecretEnv + ")")
	}
	payload.ChatID = row.Recipient
	return n.post(ctx, target, secret, payload)
}

// ErrNotifyServerLocked: a test was asked for while the server-side lock is closed.
var ErrNotifyServerLocked = errors.New("artemis: sending is disabled on the server")

// TestNotifyChannel sends a test message to one channel, so it can be tried
// before the administrator's switch is on; the server-side lock still holds. A
// PagerDuty test is resolved right after.
func (n *Notifier) TestNotifyChannel(ctx context.Context, id int64) error {
	open := func(context.Context) bool { return NotifyServerEnabled(n.Env) }
	if !open(ctx) {
		return ErrNotifyServerLocked
	}
	channel, secret, err := n.Store.NotifyChannelSecret(ctx, id)
	if err != nil {
		return err
	}
	at := n.clock()
	link := strings.TrimRight(strings.TrimSpace(os.Getenv(NotifyPublicURLEnv)), "/")
	payload := notifyPayload{EventID: "test-" + fmt.Sprint(at.UnixNano()), Channel: channel.Kind, Severity: "test", Title: "Test: " + channel.Name,
		Text: "This is a test message from Artemis Insight. Alerts sent to this channel will look like this.", URL: link,
		Workspace: "artemis", Monitor: "Test", Group: "test", incidentKey: "test-" + fmt.Sprint(at.UnixNano())}
	err = n.deliverChannel(ctx, channel, secret, payload, open)
	if err == nil && channel.Kind == NotifyPagerDuty {
		payload.Severity = "resolved"
		err = n.deliverChannel(ctx, channel, secret, payload, open)
	}
	if errors.Is(err, errNotifyLocked) {
		return ErrNotifyServerLocked
	}
	return err
}

// post sends to the Teams webhook: both locks are checked again
// immediately before it.
func (n *Notifier) post(ctx context.Context, target, secret string, payload notifyPayload) error {
	body, err := json.Marshal(payload)
	if err != nil {
		return err
	}
	timed, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	request, err := http.NewRequestWithContext(timed, http.MethodPost, target, bytes.NewReader(body))
	if err != nil {
		return err
	}
	request.Header.Set("Content-Type", "application/json")
	integrationheader.Set(request.Header, secret)
	client := n.Client
	if client == nil {
		client = http.DefaultClient
	}
	if !n.unlocked(ctx) {
		return errNotifyLocked
	}
	response, err := client.Do(request)
	if err != nil {
		return errors.New("the notification webhook could not be reached")
	}
	defer response.Body.Close()
	_, _ = io.Copy(io.Discard, io.LimitReader(response.Body, 64*1024))
	if response.StatusCode < 200 || response.StatusCode > 299 {
		return fmt.Errorf("the notification webhook answered %d", response.StatusCode)
	}
	return nil
}
