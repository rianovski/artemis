package artemis

import (
	"context"
	"errors"
	"fmt"
	"net/mail"
	"net/url"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode"
)

// Alert channels (2026-12-26): Slack, email, Telegram, PagerDuty and webhooks
// next to the team's Teams group chat (notify.go). An administrator makes a
// channel and says which teams may use it. A channel with AllAlerts gets every
// alert of those teams' workspaces; without it, only the monitors that choose
// it send there. A monitor that chooses channels sends to those alone.

// Channel kinds besides NotifyGroup, the team's Teams chat.
const (
	NotifySlack     = "slack"
	NotifyEmail     = "email"
	NotifyTelegram  = "telegram"
	NotifyPagerDuty = "pagerduty"
	NotifyWebhookTo = "webhook"
)

// NotifyTeamsChatID stands for the team's Teams group chat where a monitor
// lists the channels it chose; made channels start at 1.
const NotifyTeamsChatID int64 = 0

const (
	maxNotifyChannels   = 100
	maxNotifyRecipients = 20
	maxMonitorChannels  = 20
	maxNotifyTeams      = 100
)

// NotifyChannel is one place alerts can go. Its secret (a webhook address, a
// bot token or a routing key) is sealed in the database and never listed.
type NotifyChannel struct {
	ID   int64  `json:"id"`
	Name string `json:"name"`
	Kind string `json:"kind"`
	// Target is what may be shown: email recipients, the Telegram chat, the
	// PagerDuty region ("us" or "eu"), or a webhook's host.
	Target string   `json:"target"`
	Teams  []string `json:"teams"`
	// AllAlerts: every alert of Teams' workspaces, not only chosen monitors.
	AllAlerts bool `json:"all_alerts"`
	Enabled   bool `json:"enabled"`
	SecretSet bool `json:"secret_set"`
	// Signed: a webhook's requests carry a signature.
	Signed    bool       `json:"signed"`
	UpdatedBy string     `json:"updated_by"`
	UpdatedAt *time.Time `json:"updated_at,omitempty"`
}

// NotifySecret is what a channel needs to send, sealed as one value.
type NotifySecret struct {
	// Value: the Slack or webhook address, the Telegram bot token or the
	// PagerDuty routing key.
	Value string `json:"value,omitempty"`
	// Signing signs a webhook's requests.
	Signing string `json:"signing,omitempty"`
}

// NotifyChannelInput is a channel as an administrator saves it. On a change,
// an empty Secret or SigningSecret keeps the stored one.
type NotifyChannelInput struct {
	Name          string   `json:"name"`
	Kind          string   `json:"kind"`
	Target        string   `json:"target"`
	Secret        string   `json:"secret"`
	SigningSecret string   `json:"signing_secret"`
	Teams         []string `json:"teams"`
	AllAlerts     bool     `json:"all_alerts"`
	Enabled       bool     `json:"enabled"`
}

// NotifyChannelOption is what someone editing a monitor sees of a channel.
type NotifyChannelOption struct {
	ID        int64  `json:"id"`
	Name      string `json:"name"`
	Kind      string `json:"kind"`
	AllAlerts bool   `json:"all_alerts"`
	Enabled   bool   `json:"enabled"`
}

var (
	// ErrInvalidNotifyChannel carries the reason in its message.
	ErrInvalidNotifyChannel = errors.New("artemis: invalid alert channel")
	// ErrNotifyChannelNotFound is a channel that does not exist (any more).
	ErrNotifyChannelNotFound = errors.New("artemis: alert channel not found")
)

func invalidChannel(reason string) error {
	return fmt.Errorf("%w: %s", ErrInvalidNotifyChannel, reason)
}

// NotifyChannelReason is the reason inside an ErrInvalidNotifyChannel.
func NotifyChannelReason(err error) string {
	return strings.TrimPrefix(err.Error(), ErrInvalidNotifyChannel.Error()+": ")
}

var (
	telegramToken = regexp.MustCompile(`^[0-9]{5,20}:[A-Za-z0-9_-]{30,100}$`)
	telegramChat  = regexp.MustCompile(`^(-?[0-9]{1,20}|@[A-Za-z][A-Za-z0-9_]{3,40})$`)
	pagerDutyKey  = regexp.MustCompile(`^[A-Za-z0-9]{32}$`)
)

func hasSpaceOrControl(s string) bool {
	return strings.ContainsFunc(s, func(c rune) bool { return unicode.IsSpace(c) || unicode.IsControl(c) })
}

// Valid returns the channel trimmed, or why it cannot be saved. isNew needs the
// secret; a change may leave it out.
func (in NotifyChannelInput) Valid(isNew bool) (NotifyChannelInput, error) {
	in.Name, in.Target = strings.TrimSpace(in.Name), strings.TrimSpace(in.Target)
	in.Secret, in.SigningSecret = strings.TrimSpace(in.Secret), strings.TrimSpace(in.SigningSecret)
	if in.Name == "" || len(in.Name) > 80 || strings.ContainsFunc(in.Name, unicode.IsControl) {
		return in, invalidChannel("give the channel a name of at most 80 characters")
	}
	if len(in.Secret) > 2048 || len(in.SigningSecret) > 256 || hasSpaceOrControl(in.Secret) || hasSpaceOrControl(in.SigningSecret) {
		return in, invalidChannel("a secret has no spaces and is not that long")
	}
	teams := []string{}
	for _, team := range in.Teams {
		team = strings.TrimSpace(team)
		if team == "" || len(team) > 64 || strings.Contains(team, ",") {
			return in, invalidChannel("choose teams from the list")
		}
		if !slices.Contains(teams, team) {
			teams = append(teams, team)
		}
	}
	if len(teams) == 0 {
		return in, invalidChannel("choose at least one team")
	}
	if len(teams) > maxNotifyTeams {
		return in, invalidChannel("too many teams")
	}
	in.Teams = teams
	if in.Kind != NotifyWebhookTo {
		in.SigningSecret = ""
	}
	if isNew && in.Secret == "" && in.Kind != NotifyEmail {
		return in, invalidChannel(map[string]string{
			NotifySlack: "the Slack webhook address is required", NotifyTelegram: "the bot token is required",
			NotifyPagerDuty: "the routing key is required", NotifyWebhookTo: "the webhook address is required"}[in.Kind])
	}
	switch in.Kind {
	case NotifySlack:
		in.Target = ""
		if in.Secret != "" {
			u, err := url.Parse(in.Secret)
			if err != nil || u.Scheme != "https" || (u.Host != "hooks.slack.com" && u.Host != "hooks.slack-gov.com") || !strings.HasPrefix(u.Path, "/services/") {
				return in, invalidChannel("a Slack webhook address starts with https://hooks.slack.com/services/")
			}
		}
	case NotifyEmail:
		in.Secret = ""
		var to []string
		for _, one := range strings.FieldsFunc(in.Target, func(c rune) bool { return c == ',' || c == ';' || unicode.IsSpace(c) }) {
			address, err := mail.ParseAddress(one)
			if err != nil || address.Address != one || strings.ContainsFunc(one, func(c rune) bool { return c > unicode.MaxASCII }) {
				return in, invalidChannel("this is not an email address: " + clipText(one, 80))
			}
			if !slices.Contains(to, one) {
				to = append(to, one)
			}
		}
		if len(to) == 0 || len(to) > maxNotifyRecipients {
			return in, invalidChannel(fmt.Sprintf("give 1 to %d email addresses", maxNotifyRecipients))
		}
		in.Target = strings.Join(to, ", ")
	case NotifyTelegram:
		if in.Secret != "" && !telegramToken.MatchString(in.Secret) {
			return in, invalidChannel("this is not a Telegram bot token (from @BotFather, like 123456:ABC…)")
		}
		if !telegramChat.MatchString(in.Target) {
			return in, invalidChannel("the Telegram chat is a number (groups start with -) or an @channelname")
		}
	case NotifyPagerDuty:
		if in.Target == "" {
			in.Target = "us"
		}
		if in.Target != "us" && in.Target != "eu" {
			return in, invalidChannel("the PagerDuty region is us or eu")
		}
		if in.Secret != "" && !pagerDutyKey.MatchString(in.Secret) {
			return in, invalidChannel("a PagerDuty routing key has 32 letters and digits (Events API v2)")
		}
	case NotifyWebhookTo:
		in.Target = ""
		if in.Secret != "" {
			u, err := url.Parse(in.Secret)
			if err != nil || (u.Scheme != "https" && u.Scheme != "http") || u.Hostname() == "" || u.User != nil {
				return in, invalidChannel("the webhook address starts with https:// or http:// and holds no user name")
			}
			in.Target = u.Host
		}
	default:
		return in, invalidChannel("unknown kind of channel")
	}
	return in, nil
}

// clipText cuts at a character, never inside one.
func clipText(text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	return strings.ToValidUTF8(text[:limit], "")
}

// firstShared is the first of teams that may use the channel, "" for none.
func (c NotifyChannel) firstShared(teams []string) string {
	for _, team := range teams {
		if slices.Contains(c.Teams, team) {
			return team
		}
	}
	return ""
}

type notifyTarget struct {
	team, kind, recipient string
	channelID             int64
	channelName           string
}

// key names the target among all of a group's messages.
func (t notifyTarget) key() string { return fmt.Sprintf("%d/%s", t.channelID, t.team) }

// notifyTargets is where a monitor's alert goes. Without a choice: the Teams
// chat of each team the workspace is open to, and the channels that get all of
// those teams' alerts. With one: only what it chose. When nothing it chose is
// left (deleted, or no longer open to these teams) it goes the usual way
// rather than nowhere; a chosen channel that is switched off stays silent.
func notifyTargets(chosen []int64, teams []string, routes []NotifyRoute, channels []NotifyChannel) []notifyTarget {
	build := func(chosen []int64) (out []notifyTarget, known bool) {
		if len(chosen) == 0 || slices.Contains(chosen, NotifyTeamsChatID) {
			for _, team := range teams {
				for _, r := range routes {
					if r.TeamID == team {
						known = true
						out = append(out, notifyTarget{team: team, kind: NotifyGroup, recipient: r.ChatID, channelName: "Teams chat"})
					}
				}
			}
		}
		for _, c := range channels {
			team := c.firstShared(teams)
			if team == "" || (len(chosen) > 0 && !slices.Contains(chosen, c.ID)) {
				continue
			}
			known = true
			if c.Enabled && (len(chosen) > 0 || c.AllAlerts) {
				out = append(out, notifyTarget{team: team, kind: c.Kind, channelID: c.ID, channelName: c.Name})
			}
		}
		return out, known
	}
	out, known := build(chosen)
	if len(chosen) > 0 && !known {
		out, _ = build(nil)
	}
	return out
}

// validMonitorChannels checks a monitor's choice against what its workspace may use.
func (a *SQLAdapter) validMonitorChannels(ctx context.Context, w Workspace, chosen []int64) error {
	if len(chosen) == 0 {
		return nil
	}
	if len(chosen) > maxMonitorChannels {
		return ErrInvalidMonitor
	}
	options, err := a.NotifyChannelsFor(ctx, w)
	if err != nil {
		return err
	}
	for _, id := range chosen {
		if id != NotifyTeamsChatID && !slices.ContainsFunc(options, func(o NotifyChannelOption) bool { return o.ID == id }) {
			return ErrInvalidMonitor
		}
	}
	return nil
}
