package artemis

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"mime"
	"mime/quotedprintable"
	"net"
	"net/http"
	"net/mail"
	"net/netip"
	"net/smtp"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode"
)

// How each kind of channel is spoken to. Errors end up on the Notifications
// page and in the log, so none of them carries a webhook address or a token.

const notifySendTimeout = 15 * time.Second

// Headers of a webhook with a signing secret: the signature is
// "sha256=" + hex(HMAC-SHA256(secret, timestamp + "." + body)).
const (
	NotifyTimestampHeader = "X-Artemis-Timestamp"
	NotifySignatureHeader = "X-Artemis-Signature"
)

// NotifySMTP is the server's mail relay, from the deployment's variables.
type NotifySMTP struct {
	Host, Port, Username, Password, From string
	// TLS: "starttls" (default), "tls" (from the first byte) or "none".
	TLS string
	// Roots the server's certificate must chain to; nil: the system's.
	Roots *x509.CertPool
}

// NotifySMTPFrom reads ARTEMIS_SMTP_*; secret also reads <NAME>_FILE.
func NotifySMTPFrom(env, secret func(string) string) NotifySMTP {
	c := NotifySMTP{Host: strings.TrimSpace(env("ARTEMIS_SMTP_HOST")), Port: strings.TrimSpace(env("ARTEMIS_SMTP_PORT")),
		Username: strings.TrimSpace(env("ARTEMIS_SMTP_USERNAME")), Password: strings.TrimRight(secret("ARTEMIS_SMTP_PASSWORD"), "\r\n"),
		From: strings.TrimSpace(env("ARTEMIS_SMTP_FROM")), TLS: strings.ToLower(strings.TrimSpace(env("ARTEMIS_SMTP_TLS")))}
	if c.TLS == "" {
		c.TLS = "starttls"
	}
	if c.Port == "" {
		c.Port = map[string]string{"tls": "465", "none": "25"}[c.TLS]
		if c.Port == "" {
			c.Port = "587"
		}
	}
	return c
}

// Ready reports whether mail can be sent at all.
func (c NotifySMTP) Ready() bool { return c.Host != "" && c.From != "" }

// deliverChannel sends one payload to a channel. open is asked immediately
// before anything leaves.
func (n *Notifier) deliverChannel(ctx context.Context, c NotifyChannel, secret NotifySecret, p notifyPayload, open func(context.Context) bool) error {
	if c.Kind == NotifyEmail {
		return n.sendEmail(ctx, c, p, open)
	}
	if secret.Value == "" {
		return errors.New("the channel has no secret; enter it again")
	}
	switch c.Kind {
	case NotifySlack:
		return n.sendJSON(ctx, "Slack", secret.Value, slackMessage(p), nil, true, open)
	case NotifyTelegram:
		return n.sendJSON(ctx, "Telegram", "https://api.telegram.org/bot"+secret.Value+"/sendMessage", map[string]any{
			"chat_id": c.Target, "text": p.Title + "\n\n" + p.Text, "link_preview_options": map[string]any{"is_disabled": true}}, nil, true, open)
	case NotifyPagerDuty:
		host := "events.pagerduty.com"
		if c.Target == "eu" {
			host = "events.eu.pagerduty.com"
		}
		return n.sendJSON(ctx, "PagerDuty", "https://"+host+"/v2/enqueue", pagerDutyEvent(p, secret.Value), nil, true, open)
	case NotifyWebhookTo:
		return n.sendJSON(ctx, "The webhook", secret.Value, p, func(h http.Header, body []byte) {
			if secret.Signing == "" {
				return
			}
			at := strconv.FormatInt(n.clock().Unix(), 10)
			mac := hmac.New(sha256.New, []byte(secret.Signing))
			mac.Write([]byte(at + "."))
			mac.Write(body)
			h.Set(NotifyTimestampHeader, at)
			h.Set(NotifySignatureHeader, "sha256="+hex.EncodeToString(mac.Sum(nil)))
		}, false, open)
	}
	return errors.New("artemis: unknown channel")
}

// slackMessage: names in an alert come from what is monitored, so the three
// characters Slack gives a meaning (mentions, links) are escaped.
func slackMessage(p notifyPayload) map[string]any {
	escape := strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;").Replace
	color := map[string]string{MonitorCritical: "#d92d20", MonitorWarn: "#f79009", "resolved": "#12b76a"}[p.Severity]
	if color == "" {
		color = "#2563eb"
	}
	return map[string]any{
		"text": escape(p.Title),
		"attachments": []any{map[string]any{"color": color, "fallback": escape(p.Title), "blocks": []any{
			map[string]any{"type": "section", "text": map[string]any{"type": "mrkdwn", "text": escape(p.Text)}}}}},
	}
}

// pagerDutyEvent: a warning, its turning critical and its end are one PagerDuty
// alert, held together by the key of the monitor and the group.
func pagerDutyEvent(p notifyPayload, key string) map[string]any {
	event := map[string]any{"routing_key": key, "dedup_key": "artemis-" + p.incidentKey, "event_action": "trigger"}
	if p.Severity == "resolved" {
		event["event_action"] = "resolve"
		return event
	}
	severity := map[string]string{MonitorCritical: "critical", MonitorWarn: "warning"}[p.Severity]
	if severity == "" {
		severity = "info"
	}
	event["client"] = "Artemis Insight"
	event["payload"] = map[string]any{"summary": clipText(p.Title, 1000), "source": p.Workspace, "severity": severity,
		"component": p.Group, "group": p.Monitor, "custom_details": map[string]any{"message": p.Text, "team": p.Team}}
	if strings.HasPrefix(p.URL, "http") {
		event["client_url"] = p.URL
		event["links"] = []any{map[string]any{"href": p.URL, "text": "Open in Artemis"}}
	}
	return event
}

// sendJSON posts body. showAnswer adds what a known service answered to the
// error; a webhook's answer is never shown, since its address is free to choose.
func (n *Notifier) sendJSON(ctx context.Context, who, target string, body any, sign func(http.Header, []byte), showAnswer bool, open func(context.Context) bool) error {
	encoded, err := json.Marshal(body)
	if err != nil {
		return err
	}
	timed, cancel := context.WithTimeout(ctx, notifySendTimeout)
	defer cancel()
	request, err := http.NewRequestWithContext(timed, http.MethodPost, target, bytes.NewReader(encoded))
	if err != nil {
		return errors.New(who + " has an address that cannot be used")
	}
	request.Header.Set("Content-Type", "application/json")
	request.Header.Set("User-Agent", "Artemis-Insight")
	if sign != nil {
		sign(request.Header, encoded)
	}
	client := n.ChannelClient
	if client == nil {
		client = notifyChannelClient
	}
	if !open(ctx) {
		return errNotifyLocked
	}
	response, err := client.Do(request)
	if err != nil {
		// The error's own text holds the address.
		if errors.Is(err, errNotifyAddress) {
			return errors.New(who + " is at an address alerts are not sent to (this server itself or its cloud's metadata)")
		}
		return errors.New(who + " could not be reached")
	}
	defer response.Body.Close()
	answer, _ := io.ReadAll(io.LimitReader(response.Body, 4096))
	if response.StatusCode >= 200 && response.StatusCode <= 299 {
		return nil
	}
	reason := ""
	if showAnswer {
		reason = notifyAnswer(answer)
	}
	return fmt.Errorf("%s answered %d%s", who, response.StatusCode, reason)
}

// notifyAnswer is what Telegram ("description"), PagerDuty ("message",
// "errors") or Slack (plain text) said was wrong.
func notifyAnswer(body []byte) string {
	var known struct {
		Description string   `json:"description"`
		Message     string   `json:"message"`
		Errors      []string `json:"errors"`
	}
	text := string(body)
	if json.Unmarshal(body, &known) == nil {
		text = strings.Join(append([]string{known.Description + known.Message}, known.Errors...), " ")
	}
	text = strings.Join(strings.FieldsFunc(strings.ToValidUTF8(text, ""), func(c rune) bool { return unicode.IsSpace(c) || unicode.IsControl(c) }), " ")
	if text == "" {
		return ""
	}
	return ": " + clipText(text, 160)
}

var errNotifyAddress = errors.New("artemis: address not allowed for alerts")

// notifyAddressAllowed refuses this server itself and link-local addresses,
// where clouds answer with credentials. Private networks are allowed: that is
// where an internal receiver lives.
func notifyAddressAllowed(address string) error {
	at, err := netip.ParseAddrPort(address)
	if err != nil {
		return errNotifyAddress
	}
	ip := at.Addr().Unmap().WithZone("")
	if ip.IsLoopback() || ip.IsUnspecified() || ip.IsLinkLocalUnicast() || ip.IsMulticast() ||
		ip == netip.MustParseAddr("fd00:ec2::254") || ip == netip.MustParseAddr("100.100.100.200") {
		return errNotifyAddress
	}
	return nil
}

// notifyTransport checks the address it connects to, unless the environment
// sends the request through a proxy, whose rules then apply.
type notifyTransport struct{ direct, proxied http.RoundTripper }

func (t notifyTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	if proxy, err := http.ProxyFromEnvironment(r); err == nil && proxy != nil {
		return t.proxied.RoundTrip(r)
	}
	return t.direct.RoundTrip(r)
}

func newNotifyTransport() http.RoundTripper {
	direct := http.DefaultTransport.(*http.Transport).Clone()
	direct.Proxy = nil
	direct.DialContext = (&net.Dialer{Timeout: 10 * time.Second, Control: func(_, address string, _ syscall.RawConn) error {
		return notifyAddressAllowed(address)
	}}).DialContext
	return notifyTransport{direct: direct, proxied: http.DefaultTransport}
}

// notifyChannelClient follows no redirect: a signed body or a token goes only
// where the administrator said.
var notifyChannelClient = &http.Client{
	Transport:     newNotifyTransport(),
	CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
}

// --- Email ---

func (n *Notifier) sendEmail(ctx context.Context, c NotifyChannel, p notifyPayload, open func(context.Context) bool) error {
	var relay NotifySMTP
	if n.SMTP != nil {
		relay = n.SMTP()
	}
	if !relay.Ready() {
		return errors.New("email is not set up on the server (ARTEMIS_SMTP_HOST and ARTEMIS_SMTP_FROM)")
	}
	from, err := mail.ParseAddress(relay.From)
	if err != nil {
		return errors.New("ARTEMIS_SMTP_FROM is not an email address")
	}
	to := strings.Split(c.Target, ", ")
	message, err := emailMessage(from, to, p, n.clock())
	if err != nil {
		return err
	}
	if !open(ctx) {
		return errNotifyLocked
	}
	timed, cancel := context.WithTimeout(ctx, notifySendTimeout)
	defer cancel()
	return relay.send(timed, from.Address, to, message)
}

func emailMessage(from *mail.Address, to []string, p notifyPayload, now time.Time) ([]byte, error) {
	id := make([]byte, 16)
	if _, err := rand.Read(id); err != nil {
		return nil, err
	}
	domain := from.Address[strings.LastIndex(from.Address, "@")+1:]
	oneLine := strings.Join(strings.FieldsFunc(p.Title, unicode.IsControl), " ")
	var out bytes.Buffer
	for _, header := range [][2]string{
		{"From", from.String()}, {"To", strings.Join(to, ", ")}, {"Subject", mime.QEncoding.Encode("utf-8", oneLine)},
		{"Date", now.Format(time.RFC1123Z)}, {"Message-ID", "<" + hex.EncodeToString(id) + "@" + domain + ">"},
		// Keeps out-of-office replies away.
		{"Auto-Submitted", "auto-generated"}, {"MIME-Version", "1.0"},
		{"Content-Type", "text/plain; charset=utf-8"}, {"Content-Transfer-Encoding", "quoted-printable"},
	} {
		out.WriteString(header[0] + ": " + header[1] + "\r\n")
	}
	out.WriteString("\r\n")
	body := quotedprintable.NewWriter(&out)
	if _, err := body.Write([]byte(p.Title + "\n\n" + p.Text + "\n")); err != nil {
		return nil, err
	}
	return out.Bytes(), body.Close()
}

func (c NotifySMTP) send(ctx context.Context, from string, to []string, message []byte) error {
	unreachable := errors.New("the mail server could not be reached")
	conn, err := (&net.Dialer{}).DialContext(ctx, "tcp", net.JoinHostPort(c.Host, c.Port))
	if err != nil {
		return unreachable
	}
	defer conn.Close()
	if deadline, ok := ctx.Deadline(); ok {
		_ = conn.SetDeadline(deadline)
	}
	config := &tls.Config{ServerName: c.Host, MinVersion: tls.VersionTLS12, RootCAs: c.Roots}
	encrypted := c.TLS == "tls"
	if encrypted {
		conn = tls.Client(conn, config)
	}
	client, err := smtp.NewClient(conn, c.Host)
	if err != nil {
		if encrypted {
			return errors.New("the mail server did not answer over TLS (check ARTEMIS_SMTP_PORT, ARTEMIS_SMTP_TLS and its certificate)")
		}
		return unreachable
	}
	defer client.Close()
	switch c.TLS {
	case "tls", "none":
	case "starttls":
		if ok, _ := client.Extension("STARTTLS"); !ok {
			return errors.New("the mail server offers no STARTTLS; set ARTEMIS_SMTP_TLS=tls, or none on a trusted network")
		}
		if err := client.StartTLS(config); err != nil {
			return errors.New("the mail server's TLS certificate was not accepted")
		}
		encrypted = true
	default:
		return errors.New("ARTEMIS_SMTP_TLS must be starttls, tls or none")
	}
	if c.Username != "" {
		if !encrypted {
			return errors.New("the mail server's password is not sent without TLS (ARTEMIS_SMTP_TLS)")
		}
		_, offered := client.Extension("AUTH")
		var auth smtp.Auth = smtp.PlainAuth("", c.Username, c.Password, c.Host)
		if methods := strings.Fields(strings.ToUpper(offered)); !contains(methods, "PLAIN") && contains(methods, "LOGIN") {
			auth = &loginAuth{c.Username, c.Password}
		}
		if err := client.Auth(auth); err != nil {
			return errors.New("the mail server refused the user name or password")
		}
	}
	refused := func(err error) error {
		return errors.New("the mail server refused the message" + notifyAnswer([]byte(err.Error())))
	}
	if err := client.Mail(from); err != nil {
		return refused(err)
	}
	for _, one := range to {
		if err := client.Rcpt(one); err != nil {
			return refused(err)
		}
	}
	data, err := client.Data()
	if err != nil {
		return refused(err)
	}
	if _, err := data.Write(message); err != nil {
		return refused(err)
	}
	if err := data.Close(); err != nil {
		return refused(err)
	}
	// Accepted: a failed goodbye must not send it again.
	_ = client.Quit()
	return nil
}

// loginAuth is AUTH LOGIN, the only password method some servers offer.
type loginAuth struct{ username, password string }

func (a *loginAuth) Start(*smtp.ServerInfo) (string, []byte, error) { return "LOGIN", nil, nil }

func (a *loginAuth) Next(prompt []byte, more bool) ([]byte, error) {
	if !more {
		return nil, nil
	}
	switch strings.ToLower(strings.TrimSpace(string(prompt))) {
	case "username:":
		return []byte(a.username), nil
	case "password:":
		return []byte(a.password), nil
	}
	return nil, errors.New("artemis: unexpected question from the mail server")
}
