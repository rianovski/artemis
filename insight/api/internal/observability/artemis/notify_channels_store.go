package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"
)

// notifyChannelSchema follows notifySchema, whose outbox and the monitors table
// it extends. "pagerduty" is longer than the outbox's first channel column.
var notifyChannelSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_notify_channels (
		id BIGSERIAL PRIMARY KEY,
		name VARCHAR(80) NOT NULL UNIQUE,
		kind VARCHAR(16) NOT NULL,
		target TEXT NOT NULL DEFAULT '',
		secret TEXT NOT NULL DEFAULT '',
		signed BOOLEAN NOT NULL DEFAULT FALSE,
		teams JSONB NOT NULL DEFAULT '[]'::jsonb,
		all_alerts BOOLEAN NOT NULL DEFAULT FALSE,
		enabled BOOLEAN NOT NULL DEFAULT TRUE,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`ALTER TABLE observability.observability_notify_outbox ALTER COLUMN channel TYPE VARCHAR(16);`,
	`ALTER TABLE observability.observability_notify_outbox ADD COLUMN IF NOT EXISTS channel_id BIGINT NOT NULL DEFAULT 0;`,
	`ALTER TABLE observability.observability_notify_outbox ADD COLUMN IF NOT EXISTS channel_name VARCHAR(80) NOT NULL DEFAULT '';`,
	`ALTER TABLE observability.observability_monitors ADD COLUMN IF NOT EXISTS channels JSONB NOT NULL DEFAULT '[]'::jsonb;`,
}

const notifyChannelColumns = `id, name, kind, target, secret, signed, teams::text, all_alerts, enabled, updated_by, updated_at`

func scanNotifyChannel(row monitorScanner) (c NotifyChannel, sealed string, err error) {
	var teams string
	var at time.Time
	if err = row.Scan(&c.ID, &c.Name, &c.Kind, &c.Target, &sealed, &c.Signed, &teams, &c.AllAlerts, &c.Enabled, &c.UpdatedBy, &at); err != nil {
		return c, "", err
	}
	c.Teams, c.SecretSet, c.UpdatedAt = decodeNames(teams), sealed != "", &at
	return c, sealed, nil
}

// NotifyChannels lists every channel, without its secret.
func (a *SQLAdapter) NotifyChannels(ctx context.Context) ([]NotifyChannel, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+notifyChannelColumns+` FROM observability.observability_notify_channels ORDER BY name`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []NotifyChannel{}
	for rows.Next() {
		c, _, err := scanNotifyChannel(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// NotifyChannelsFor lists what a workspace's monitors may choose: the Teams
// chat when one of its teams has one, and the channels open to its teams.
func (a *SQLAdapter) NotifyChannelsFor(ctx context.Context, w Workspace) ([]NotifyChannelOption, error) {
	teams, err := a.WorkspaceTeams(ctx, w)
	if err != nil {
		return nil, err
	}
	routes, err := a.NotifyRoutes(ctx)
	if err != nil {
		return nil, err
	}
	channels, err := a.NotifyChannels(ctx)
	if err != nil {
		return nil, err
	}
	out := []NotifyChannelOption{}
	for _, r := range routes {
		if contains(teams, r.TeamID) {
			out = append(out, NotifyChannelOption{ID: NotifyTeamsChatID, Name: "Teams chat", Kind: NotifyGroup, AllAlerts: true, Enabled: true})
			break
		}
	}
	for _, c := range channels {
		if c.firstShared(teams) != "" {
			out = append(out, NotifyChannelOption{ID: c.ID, Name: c.Name, Kind: c.Kind, AllAlerts: c.AllAlerts, Enabled: c.Enabled})
		}
	}
	return out, nil
}

// NotifyChannelSecret reads one channel with its secret opened, to send with.
func (a *SQLAdapter) NotifyChannelSecret(ctx context.Context, id int64) (NotifyChannel, NotifySecret, error) {
	a.ensureSchema(ctx)
	c, sealed, err := scanNotifyChannel(a.db.QueryRowContext(ctx, `SELECT `+notifyChannelColumns+`
		FROM observability.observability_notify_channels WHERE id = $1`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return c, NotifySecret{}, ErrNotifyChannelNotFound
	}
	if err != nil {
		return c, NotifySecret{}, err
	}
	secret, err := a.openNotifySecret(sealed)
	return c, secret, err
}

func (a *SQLAdapter) openNotifySecret(sealed string) (NotifySecret, error) {
	var secret NotifySecret
	if sealed == "" {
		return secret, nil
	}
	if a.box == nil {
		return secret, errors.New("the channel's secret cannot be opened: ARTEMIS_ENCRYPTION_KEY is not set")
	}
	plain, err := a.box.Decrypt(sealed)
	if err != nil || json.Unmarshal([]byte(plain), &secret) != nil {
		return NotifySecret{}, errors.New("the channel's secret cannot be opened: ARTEMIS_ENCRYPTION_KEY has changed; enter the secret again")
	}
	return secret, nil
}

// SaveNotifyChannel makes (id 0) or changes a channel, audited without its
// secret. The kind of a channel never changes.
func (a *SQLAdapter) SaveNotifyChannel(ctx context.Context, id int64, in NotifyChannelInput, by string) (NotifyChannel, error) {
	in, err := in.Valid(id == 0)
	if err != nil {
		return NotifyChannel{}, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return NotifyChannel{}, err
	}
	defer tx.Rollback()
	var (
		before NotifyChannel
		sealed string
	)
	if id != 0 {
		before, sealed, err = scanNotifyChannel(tx.QueryRowContext(ctx, `SELECT `+notifyChannelColumns+`
			FROM observability.observability_notify_channels WHERE id = $1 FOR UPDATE`, id))
		if errors.Is(err, sql.ErrNoRows) {
			return NotifyChannel{}, ErrNotifyChannelNotFound
		}
		if err != nil {
			return NotifyChannel{}, err
		}
		if before.Kind != in.Kind {
			return NotifyChannel{}, invalidChannel("the kind of a channel cannot change; make a new one")
		}
		if in.Kind == NotifyWebhookTo && in.Secret == "" {
			in.Target = before.Target
		}
	} else {
		var count int
		if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_notify_channels`).Scan(&count); err != nil {
			return NotifyChannel{}, err
		}
		if count >= maxNotifyChannels {
			return NotifyChannel{}, invalidChannel(fmt.Sprintf("there are already %d channels", maxNotifyChannels))
		}
	}
	signed := before.Signed
	if in.Secret != "" || in.SigningSecret != "" {
		if a.box == nil {
			return NotifyChannel{}, invalidChannel("a secret cannot be kept here: ARTEMIS_ENCRYPTION_KEY is not set")
		}
		secret := NotifySecret{Value: in.Secret, Signing: in.SigningSecret}
		if secret.Value == "" || (secret.Signing == "" && before.Signed) {
			kept, err := a.openNotifySecret(sealed)
			if err != nil {
				return NotifyChannel{}, invalidChannel(err.Error())
			}
			if secret.Value == "" {
				secret.Value = kept.Value
			}
			if secret.Signing == "" {
				secret.Signing = kept.Signing
			}
		}
		signed = secret.Signing != ""
		plain, err := json.Marshal(secret)
		if err != nil {
			return NotifyChannel{}, err
		}
		if sealed, err = a.box.Encrypt(string(plain)); err != nil {
			return NotifyChannel{}, err
		}
	}
	var taken bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_notify_channels WHERE name = $1 AND id <> $2)`, in.Name, id).Scan(&taken); err != nil {
		return NotifyChannel{}, err
	}
	if taken {
		return NotifyChannel{}, invalidChannel("another channel already has this name")
	}
	teams, err := json.Marshal(in.Teams)
	if err != nil {
		return NotifyChannel{}, err
	}
	args := []any{in.Name, in.Kind, in.Target, sealed, signed, string(teams), in.AllAlerts, in.Enabled, clip(by, 255)}
	query := `INSERT INTO observability.observability_notify_channels (name, kind, target, secret, signed, teams, all_alerts, enabled, updated_by)
		VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7, $8, $9) RETURNING ` + notifyChannelColumns
	if id != 0 {
		query = `UPDATE observability.observability_notify_channels SET name = $1, kind = $2, target = $3, secret = $4, signed = $5, teams = $6::jsonb,
			all_alerts = $7, enabled = $8, updated_by = $9, updated_at = NOW() WHERE id = $10 RETURNING ` + notifyChannelColumns
		args = append(args, id)
	}
	saved, _, err := scanNotifyChannel(tx.QueryRowContext(ctx, query, args...))
	if err != nil {
		return NotifyChannel{}, err
	}
	if err := auditNotify(ctx, tx, fmt.Sprintf("channel:%d", saved.ID), by, map[string]any{"name": saved.Name, "kind": saved.Kind, "teams": saved.Teams,
		"all_alerts": saved.AllAlerts, "enabled": saved.Enabled, "secret_changed": in.Secret != "" || in.SigningSecret != ""}); err != nil {
		return NotifyChannel{}, err
	}
	return saved, tx.Commit()
}

// DeleteNotifyChannel removes a channel, audited. Monitors that chose only it
// go back to their teams' usual channels (notifyTargets).
func (a *SQLAdapter) DeleteNotifyChannel(ctx context.Context, id int64, by string) error {
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var name string
	err = tx.QueryRowContext(ctx, `DELETE FROM observability.observability_notify_channels WHERE id = $1 RETURNING name`, id).Scan(&name)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotifyChannelNotFound
	}
	if err != nil {
		return err
	}
	if err := auditNotify(ctx, tx, fmt.Sprintf("channel:%d", id), by, map[string]any{"name": name, "removed": true}); err != nil {
		return err
	}
	return tx.Commit()
}

func encodeIDs(ids []int64) any {
	if ids == nil {
		return nil
	}
	encoded, _ := json.Marshal(ids)
	return string(encoded)
}

func decodeIDs(encoded string) []int64 {
	var ids []int64
	if err := json.Unmarshal([]byte(encoded), &ids); err != nil || ids == nil {
		return []int64{}
	}
	return ids
}
