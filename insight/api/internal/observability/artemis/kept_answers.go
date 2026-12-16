package artemis

import (
	"bytes"
	"compress/gzip"
	"context"
	"encoding/json"
	"log/slog"
	"reflect"
	"sort"
	"sync"
	"time"
)

// A starting API had an empty cache: every tab nobody had opened since the
// deploy read cold, 2-26 s on DemoShop (2026-12-11), and development deploys
// several times a day. A page's answers are kept in the database too, at
// most once per keepEvery for each, and a starting API reads them back
// (RecallAnswers) before it says it is ready: a page opened after a deploy
// shows its last answer at once, with its age, while a newer one is read
// (shared.go).
//
// Only aggregates and inventories are kept (keptKinds): never log lines,
// spans, sessions, error messages, grouped span attributes, query texts or
// process command lines, which carry what applications log or send
// (SECURITY.md: payloads are kept per their classification).

// KeptAnswer is an answer as the database keeps it: its JSON, gzipped.
type KeptAnswer struct {
	Key   string
	Kind  string
	At    time.Time
	Fresh time.Duration
	Keep  time.Duration
	Body  []byte
}

// AnswerKeeper is where answers are kept between API starts (SQLAdapter).
type AnswerKeeper interface {
	KeepAnswer(ctx context.Context, a KeptAnswer) error
	// KeptAnswers returns at most limit answers read since since, the latest
	// first, and forgets older ones.
	KeptAnswers(ctx context.Context, since time.Time, limit int) ([]KeptAnswer, error)
}

const (
	// keepEvery is how often one key's answer is written: a page kept warm
	// reads it again every 45 s.
	keepEvery = 5 * time.Minute
	// keptMaxBytes leaves out an answer too large to be worth reading back.
	keptMaxBytes = 4 << 20
	// keepQueue answers wait to be written; past it one is written later.
	keepQueue = 32
	// keepTimeout bounds one write.
	keepTimeout = 10 * time.Second
)

// keptKinds are the answers kept, by Go type, with how to read one back.
var keptKinds = map[string]func(body []byte) (any, error){}

// keepKind keeps answers of type T, as shared reads return them (*Overview,
// []WorkspaceSummary).
func keepKind[T any]() {
	var zero T
	keptKinds[reflect.TypeOf(&zero).Elem().String()] = func(body []byte) (any, error) {
		var value T
		err := decodeKept(body, &value)
		return value, err
	}
}

func keptKindOf(value any) string {
	if value == nil {
		return ""
	}
	return reflect.TypeOf(value).String()
}

func init() {
	// The workspace list every page opens with (5.2 s cold after a restart,
	// 2026-12-12).
	keepKind[[]WorkspaceSummary]()
	// APM, Infrastructure and Integrations: rates, counts and inventories.
	keepKind[*Overview]()
	keepKind[*ServiceDetail]()
	keepKind[*ServiceLinks]()
	keepKind[*ServiceMap]()
	keepKind[*UniversalServices]()
	keepKind[*SLOs]()
	keepKind[*Deployments]()
	keepKind[*DeploymentChecks]()
	keepKind[*Workloads]()
	keepKind[*Kubernetes]()
	keepKind[*Hosts]()
	keepKind[*Network]()
	keepKind[*DNS]()
	keepKind[*Synthetics]()
	keepKind[*Databases]()
	keepKind[*Queues]()
	keepKind[*Watchdog]()
	keepKind[*Events]()
	keepKind[*MetricCatalog]()
	// Security: the findings of the agents' scans, as the Security page
	// lists them. (Not the trend: it holds a part outside its JSON.)
	keepKind[*Security]()
	keepKind[*SecurityInventory]()
	keepKind[*PostureFailures]()
	keepKind[*SecurityOverviewTrend]()
}

// keeper writes answers in the background, one at a time.
type keeper struct {
	store AnswerKeeper
	queue chan keptValue
	mu    sync.Mutex
	// last is when each key was last queued or read back.
	last map[string]time.Time
}

type keptValue struct {
	key   string
	entry cacheEntry
}

// KeepAnswersIn keeps the answers of shared reads in store, which a starting
// API reads back (RecallAnswers).
func (s *Service) KeepAnswersIn(store AnswerKeeper) *Service {
	k := &keeper{store: store, queue: make(chan keptValue, keepQueue), last: map[string]time.Time{}}
	go k.run()
	s.mu.Lock()
	s.keeper = k
	s.mu.Unlock()
	return s
}

// offer queues an answer to be written when it is of a kept kind and its
// key's last one is older than keepEvery.
func (k *keeper) offer(key string, entry cacheEntry) {
	if _, kept := keptKinds[keptKindOf(entry.value)]; !kept {
		return
	}
	k.mu.Lock()
	defer k.mu.Unlock()
	if last, ok := k.last[key]; ok && entry.at.Sub(last) < keepEvery {
		return
	}
	if len(k.last) > 4*maxCacheEntries {
		for other, at := range k.last {
			if entry.at.Sub(at) > keepEvery {
				delete(k.last, other)
			}
		}
	}
	select {
	case k.queue <- keptValue{key: key, entry: entry}:
		k.last[key] = entry.at
	default:
		// Writes are behind: the next read of this key offers it again.
	}
}

func (k *keeper) run() {
	for v := range k.queue {
		k.write(v)
	}
}

func (k *keeper) write(v keptValue) {
	body, err := encodeKept(v.entry.value)
	if err != nil || len(body) > keptMaxBytes {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), keepTimeout)
	defer cancel()
	err = k.store.KeepAnswer(ctx, KeptAnswer{Key: v.key, Kind: keptKindOf(v.entry.value), At: v.entry.at, Fresh: v.entry.fresh(), Keep: v.entry.kept(), Body: body})
	if err != nil {
		slog.Default().Warn("observability: keep answer", slog.String("cause", err.Error()))
	}
}

func encodeKept(value any) ([]byte, error) {
	var buf bytes.Buffer
	zw := gzip.NewWriter(&buf)
	if err := json.NewEncoder(zw).Encode(value); err != nil {
		return nil, err
	}
	if err := zw.Close(); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

func decodeKept(body []byte, into any) error {
	zr, err := gzip.NewReader(bytes.NewReader(body))
	if err != nil {
		return err
	}
	defer zr.Close()
	return json.NewDecoder(zr).Decode(into)
}

// RecallAnswers reads the kept answers back into the cache, at most
// maxCacheEntries and none older than sharedStaleFor, without replacing one
// read since; it returns how many it read back. A starting API calls it
// before it is ready.
func (s *Service) RecallAnswers(ctx context.Context) (int, error) {
	s.mu.Lock()
	k := s.keeper
	now := s.now()
	s.mu.Unlock()
	if k == nil {
		return 0, nil
	}
	kept, err := k.store.KeptAnswers(ctx, now.Add(-sharedStaleFor), maxCacheEntries)
	if err != nil {
		return 0, err
	}
	// Decoded before the lock: a list of workloads can take milliseconds.
	type recalled struct {
		key   string
		entry cacheEntry
	}
	back := make([]recalled, 0, len(kept))
	for _, a := range kept {
		readBack, ok := keptKinds[a.Kind]
		if !ok {
			continue
		}
		value, err := readBack(a.Body)
		if err != nil {
			continue
		}
		back = append(back, recalled{key: a.Key, entry: cacheEntry{at: a.At, value: value, ttl: a.Fresh, keep: a.Keep}})
	}
	// The oldest first, so that past maxCacheEntries the latest stay.
	sort.Slice(back, func(i, j int) bool { return back[i].entry.at.Before(back[j].entry.at) })
	n := 0
	s.mu.Lock()
	for _, r := range back {
		if _, read := s.cache[r.key]; read {
			continue
		}
		s.store(r.key, r.entry)
		n++
	}
	s.mu.Unlock()
	k.mu.Lock()
	for _, r := range back {
		if last, ok := k.last[r.key]; !ok || r.entry.at.After(last) {
			k.last[r.key] = r.entry.at
		}
	}
	k.mu.Unlock()
	return n, nil
}

var keptAnswersSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_kept_answers (
		cache_key TEXT PRIMARY KEY,
		kind VARCHAR(128) NOT NULL,
		read_at TIMESTAMP WITH TIME ZONE NOT NULL,
		fresh_ms BIGINT NOT NULL,
		keep_ms BIGINT NOT NULL,
		body BYTEA NOT NULL
	);`,
	`CREATE INDEX IF NOT EXISTS observability_kept_answers_read_at ON observability.observability_kept_answers (read_at);`,
}

// KeepAnswer writes an answer, unless one read later is already kept.
func (a *SQLAdapter) KeepAnswer(ctx context.Context, k KeptAnswer) error {
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `INSERT INTO observability.observability_kept_answers (cache_key, kind, read_at, fresh_ms, keep_ms, body)
		VALUES ($1, $2, $3, $4, $5, $6)
		ON CONFLICT (cache_key) DO UPDATE SET kind = EXCLUDED.kind, read_at = EXCLUDED.read_at,
			fresh_ms = EXCLUDED.fresh_ms, keep_ms = EXCLUDED.keep_ms, body = EXCLUDED.body
		WHERE observability.observability_kept_answers.read_at < EXCLUDED.read_at`,
		k.Key, k.Kind, k.At.UTC(), k.Fresh.Milliseconds(), k.Keep.Milliseconds(), k.Body)
	return err
}

// KeptAnswers returns at most limit answers read since since, the latest
// first, after deleting the older ones.
func (a *SQLAdapter) KeptAnswers(ctx context.Context, since time.Time, limit int) ([]KeptAnswer, error) {
	a.ensureSchema(ctx)
	if _, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_kept_answers WHERE read_at < $1`, since.UTC()); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `SELECT cache_key, kind, read_at, fresh_ms, keep_ms, body
		FROM observability.observability_kept_answers
		WHERE read_at >= $1
		ORDER BY read_at DESC
		LIMIT $2`, since.UTC(), limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []KeptAnswer{}
	for rows.Next() {
		var (
			k           KeptAnswer
			fresh, keep int64
		)
		if err := rows.Scan(&k.Key, &k.Kind, &k.At, &fresh, &keep, &k.Body); err != nil {
			return nil, err
		}
		k.Fresh, k.Keep = time.Duration(fresh)*time.Millisecond, time.Duration(keep)*time.Millisecond
		out = append(out, k)
	}
	return out, rows.Err()
}
