package artemis

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/mail"
	"strings"
	"testing"
	"time"
)

const (
	testTelegramToken = "123456:abcdefghijklmnopqrstuvwxyz0123456789"
	testPagerDutyKey  = "0123456789abcdef0123456789abcdef"
	testSlackURL      = "https://hooks.slack.com/services/T0/B0/xyz"
)

func TestChannelInputIsChecked(t *testing.T) {
	good := []NotifyChannelInput{
		{Name: "a", Kind: NotifySlack, Secret: testSlackURL},
		{Name: "a", Kind: NotifyEmail, Target: "ana@example.com; budi@example.com ana@example.com"},
		{Name: "a", Kind: NotifyTelegram, Secret: testTelegramToken, Target: "-1001234567890"},
		{Name: "a", Kind: NotifyTelegram, Secret: testTelegramToken, Target: "@artemis_alerts"},
		{Name: "a", Kind: NotifyPagerDuty, Secret: testPagerDutyKey},
		{Name: "a", Kind: NotifyWebhookTo, Secret: "http://n8n.internal:5678/hook?k=v", SigningSecret: "s"},
	}
	for _, in := range good {
		in.Teams = []string{"lab"}
		out, err := in.Valid(true)
		if err != nil {
			t.Errorf("%s %q: %v", in.Kind, in.Target, err)
		}
		if in.Kind == NotifyEmail && out.Target != "ana@example.com, budi@example.com" {
			t.Errorf("recipients = %q", out.Target)
		}
		if in.Kind == NotifyWebhookTo && out.Target != "n8n.internal:5678" {
			t.Errorf("a webhook shows %q", out.Target)
		}
	}
	bad := []NotifyChannelInput{
		{Name: "", Kind: NotifySlack, Secret: testSlackURL},
		{Name: "a", Kind: "pigeon", Secret: "x"},
		{Name: "a", Kind: NotifySlack},
		{Name: "a", Kind: NotifySlack, Secret: "https://example.com/services/T0/B0/x"},
		{Name: "a", Kind: NotifySlack, Secret: "http://hooks.slack.com/services/T0/B0/x"},
		{Name: "a", Kind: NotifyEmail, Target: ""},
		{Name: "a", Kind: NotifyEmail, Target: "Ana <ana@example.com>"},
		{Name: "a", Kind: NotifyEmail, Target: strings.Repeat("a@example.com,", 1) + "not-an-address"},
		{Name: "a", Kind: NotifyTelegram, Secret: "123:short", Target: "-1"},
		{Name: "a", Kind: NotifyTelegram, Secret: testTelegramToken, Target: "a chat"},
		{Name: "a", Kind: NotifyPagerDuty, Secret: "short"},
		{Name: "a", Kind: NotifyPagerDuty, Secret: testPagerDutyKey, Target: "mars"},
		{Name: "a", Kind: NotifyWebhookTo, Secret: "ftp://example.com/x"},
		{Name: "a", Kind: NotifyWebhookTo, Secret: "https://user:pw@example.com/x"},
	}
	for _, in := range bad {
		in.Teams = []string{"lab"}
		if _, err := in.Valid(true); !errors.Is(err, ErrInvalidNotifyChannel) {
			t.Errorf("%+v passed: %v", in, err)
		}
	}
	if _, err := (NotifyChannelInput{Name: "a", Kind: NotifySlack, Secret: testSlackURL}).Valid(true); err == nil {
		t.Error("a channel without a team passed")
	}
	if _, err := (NotifyChannelInput{Name: "a", Kind: NotifySlack, Teams: []string{"lab"}}).Valid(false); err != nil {
		t.Errorf("a change that keeps the secret: %v", err)
	}
}

func TestWhereAnAlertGoes(t *testing.T) {
	teams := []string{"lab", "web"}
	routes := []NotifyRoute{{TeamID: "lab", ChatID: "19:lab"}, {TeamID: "network", ChatID: "19:net"}}
	channels := []NotifyChannel{
		{ID: 1, Name: "all", Kind: NotifySlack, Teams: []string{"web", "lab"}, AllAlerts: true, Enabled: true},
		{ID: 2, Name: "chosen", Kind: NotifyPagerDuty, Teams: []string{"lab"}, Enabled: true},
		{ID: 3, Name: "off", Kind: NotifyEmail, Teams: []string{"lab"}, AllAlerts: true},
		{ID: 4, Name: "other team", Kind: NotifySlack, Teams: []string{"network"}, AllAlerts: true, Enabled: true},
	}
	cases := []struct {
		name   string
		chosen []int64
		want   string
	}{
		{"no choice: the Teams chat and what gets all alerts, once each", nil, "0 1"},
		{"one channel", []int64{2}, "2"},
		{"the Teams chat and a channel", []int64{0, 2}, "0 2"},
		{"a channel that is off stays silent", []int64{3}, ""},
		{"another team's channel is not used", []int64{2, 4}, "2"},
		{"nothing chosen is left: the usual way", []int64{99}, "0 1"},
	}
	for _, c := range cases {
		got := []string{}
		for _, to := range notifyTargets(c.chosen, teams, routes, channels) {
			got = append(got, string(rune('0'+to.channelID)))
		}
		if strings.Join(got, " ") != c.want {
			t.Errorf("%s: %v, want %q", c.name, got, c.want)
		}
	}
}

func channelStore(c NotifyChannel, secret NotifySecret) *fakeNotifyStore {
	c.ID, c.Teams, c.AllAlerts, c.Enabled = 5, []string{"lab"}, true, true
	return &fakeNotifyStore{enabled: true, teams: []string{"lab"}, channels: []NotifyChannel{c}, secrets: map[int64]NotifySecret{5: secret}}
}

func TestChannelsObeyBothLocks(t *testing.T) {
	for _, open := range []struct {
		enabled bool
		env     string
	}{{false, "true"}, {true, ""}, {true, "TRUE"}, {false, ""}} {
		for _, kind := range []string{NotifySlack, NotifyTelegram, NotifyPagerDuty, NotifyWebhookTo, NotifyEmail} {
			store := channelStore(NotifyChannel{Kind: kind, Target: "ana@example.com"}, NotifySecret{Value: "https://example.com/x"})
			store.enabled = open.enabled
			n := newTestNotifier(store, open.env, &http.Client{Transport: forbiddenTransport{t}})
			n.ChannelClient = n.Client
			n.OnEvents(context.Background(), notifyTestMonitor(), []MonitorEvent{notifyTestEvent(MonitorCritical)})
			if got := store.statuses(); got[NotifyHeld] != 1 || len(store.rows) != 1 {
				t.Errorf("%s: %v", kind, got)
			}
			store.rows[0].Status = NotifyPending
			n.Drain(context.Background())
			if store.statuses()[NotifySent] != 0 {
				t.Errorf("%s: sent while a lock was closed", kind)
			}
			if open.env != "true" {
				if err := n.TestNotifyChannel(context.Background(), 5); !errors.Is(err, ErrNotifyServerLocked) {
					t.Errorf("%s: a test with the server lock closed: %v", kind, err)
				}
			}
		}
	}
}

func TestSlackTextCannotMentionAnyone(t *testing.T) {
	encoded, _ := json.Marshal(slackMessage(notifyPayload{Title: "Critical: <!channel>", Text: "group <@U1> & more"}))
	var back map[string]any
	_ = json.Unmarshal(encoded, &back)
	if back["text"] != "Critical: &lt;!channel&gt;" || strings.Contains(string(encoded), "<@U1>") || strings.Contains(string(encoded), `\u003c`) {
		t.Fatalf("message = %s", encoded)
	}
}

func TestEmailHeadersCannotBeInjected(t *testing.T) {
	from := &mail.Address{Name: "Artemis", Address: "artemis@example.com"}
	message, err := emailMessage(from, []string{"ana@example.com"}, notifyPayload{Title: "Kritis: é\r\nBcc: eve@example.com", Text: "isi"}, time.Now())
	if err != nil {
		t.Fatal(err)
	}
	parsed, err := mail.ReadMessage(strings.NewReader(string(message)))
	if err != nil || parsed.Header.Get("Bcc") != "" || parsed.Header.Get("To") != "ana@example.com" {
		t.Fatalf("%v, headers %v", err, parsed.Header)
	}
}

func TestErrorsNeverCarryASecret(t *testing.T) {
	broken := &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) { return nil, errors.New("dial " + r.URL.String()) })}
	for kind, secret := range map[string]string{NotifySlack: testSlackURL, NotifyTelegram: testTelegramToken, NotifyPagerDuty: testPagerDutyKey, NotifyWebhookTo: "https://example.com/topsecret"} {
		n := &Notifier{ChannelClient: broken}
		err := n.deliverChannel(context.Background(), NotifyChannel{Kind: kind, Target: "-1"}, NotifySecret{Value: secret}, notifyPayload{}, func(context.Context) bool { return true })
		if err == nil || strings.Contains(err.Error(), secret) || strings.Contains(err.Error(), "topsecret") {
			t.Errorf("%s: %v", kind, err)
		}
	}
}

type roundTrip func(*http.Request) (*http.Response, error)

func (f roundTrip) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestAWebhooksAnswerIsNotShownAndRequestsAreSigned(t *testing.T) {
	var got *http.Request
	var body []byte
	client := &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		got = r
		body, _ = io.ReadAll(r.Body)
		return &http.Response{StatusCode: 500, Body: io.NopCloser(strings.NewReader("internal page")), Header: http.Header{}, Request: r}, nil
	})}
	n := &Notifier{ChannelClient: client, Now: func() time.Time { return time.Unix(1700000000, 0) }}
	err := n.deliverChannel(context.Background(), NotifyChannel{Kind: NotifyWebhookTo}, NotifySecret{Value: "https://example.com/x", Signing: "s3"}, notifyPayload{Title: "t"}, func(context.Context) bool { return true })
	if err == nil || strings.Contains(err.Error(), "internal page") || !strings.Contains(err.Error(), "500") {
		t.Fatalf("err = %v", err)
	}
	mac := hmac.New(sha256.New, []byte("s3"))
	mac.Write([]byte("1700000000." + string(body)))
	if got.Header.Get(NotifySignatureHeader) != "sha256="+hex.EncodeToString(mac.Sum(nil)) || got.Header.Get(NotifyTimestampHeader) != "1700000000" {
		t.Fatalf("headers = %v", got.Header)
	}
}

func TestAlertsAreNotSentToThisServerOrItsCloudMetadata(t *testing.T) {
	for address, allowed := range map[string]bool{"127.0.0.1:80": false, "[::1]:80": false, "169.254.169.254:80": false, "[::ffff:169.254.169.254]:80": false, "[fe80::1%eth0]:80": false,
		"0.0.0.0:80": false, "[fd00:ec2::254]:80": false, "10.0.0.5:443": true, "93.184.216.34:443": true} {
		if (notifyAddressAllowed(address) == nil) != allowed {
			t.Errorf("%s: allowed %v", address, !allowed)
		}
	}
}
