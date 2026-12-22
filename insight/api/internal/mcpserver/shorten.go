package mcpserver

import (
	"bytes"
	"encoding/json"
	"fmt"
	"math"
	"sort"
	"strings"
	"unicode/utf8"
)

// maxAnswerBytes is about 12,000 tokens. The web's pages carry every row and
// chart point for the browser to draw; an assistant pays for each of them in
// context, and most clients refuse or cut answers much longer than this.
const maxAnswerBytes = 40_000

// limits is one step of shortening: rows kept per list, points per chart
// line, characters per text.
type limits struct{ rows, points, text int }

var steps = []limits{{100, 30, 4000}, {50, 24, 2000}, {25, 16, 1000}, {15, 12, 600}, {8, 8, 400}, {4, 6, 240}, {2, 4, 160}, {1, 2, 80}}

type envelope struct {
	OpenIn    string   `json:"open_in_artemis,omitempty"`
	Partial   string   `json:"partial,omitempty"`
	Redacted  string   `json:"redacted,omitempty"`
	Shortened []string `json:"shortened,omitempty"`
	Data      any      `json:"data"`
}

// answer writes data as the text an assistant gets: empty fields dropped,
// and lists, charts and texts cut only as far as it takes to fit.
func answer(data any, link string, partial bool) (string, error) {
	out := envelope{OpenIn: link}
	secrets := 0
	data = clean("", data, &secrets)
	if secrets > 0 {
		out.Redacted = fmt.Sprintf("%d values that look like credentials were replaced with %s", secrets, redacted)
	}
	if partial {
		out.Partial = "Some sources were still being read. Call again in a few seconds for the whole answer."
	}
	for _, step := range steps {
		cut := cutter{limits: step, notes: map[string]string{}}
		out.Data = cut.value("", data)
		out.Shortened = cut.list()
		text, err := encode(out)
		if err != nil {
			return "", err
		}
		if len(text) <= maxAnswerBytes {
			return text, nil
		}
	}
	return "", fmt.Errorf("the answer is too long; use a shorter range or a narrower filter")
}

func encode(v any) (string, error) {
	var b bytes.Buffer
	enc := json.NewEncoder(&b)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(v); err != nil {
		return "", err
	}
	return string(bytes.TrimSpace(b.Bytes())), nil
}

// keepRows keeps, in each list of the page, the rows that mention text.
func keepRows(data any, text string) {
	object, _ := data.(map[string]any)
	text = strings.ToLower(strings.TrimSpace(text))
	if object == nil || text == "" {
		return
	}
	for key, value := range object {
		list, ok := value.([]any)
		if !ok {
			continue
		}
		kept := []any{}
		for _, row := range list {
			if written, err := encode(row); err == nil && strings.Contains(strings.ToLower(written), text) {
				kept = append(kept, row)
			}
		}
		object[key] = kept
	}
}

type cutter struct {
	limits
	notes map[string]string // by path, so a list inside each row is told once
}

func (c *cutter) list() []string {
	out := make([]string, 0, len(c.notes))
	for path, note := range c.notes {
		if path == "" {
			path = "data"
		}
		out = append(out, path+": "+note)
	}
	sort.Strings(out)
	const most = 12
	if len(out) > most {
		out = append(out[:most], fmt.Sprintf("and %d more fields", len(out)-most))
	}
	return out
}

func (c *cutter) value(path string, v any) any {
	switch v := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(v))
		for key, child := range v {
			at := key
			if path != "" {
				at = path + "." + key
			}
			if kept := c.value(at, child); !empty(kept) {
				out[key] = kept
			}
		}
		return out
	case []any:
		if isLine(v) {
			if len(v) > c.points {
				c.notes[path] = "chart points thinned, each kept point is the furthest from average in its span"
				v = thin(v, c.points)
			}
			return v
		}
		if len(v) > c.rows {
			if _, told := c.notes[path]; !told {
				c.notes[path] = fmt.Sprintf("first %d of %d", c.rows, len(v))
				if nested(path) {
					c.notes[path] = fmt.Sprintf("at most %d kept in each", c.rows)
				}
			}
			v = v[:c.rows]
		}
		out := make([]any, len(v))
		for i, child := range v {
			out[i] = c.value(path+"[]", child)
		}
		return out
	case string:
		if len(v) > c.text {
			c.notes[path] = fmt.Sprintf("text cut at %d characters", c.text)
			end := c.text
			for end > 0 && !utf8.RuneStart(v[end]) {
				end--
			}
			return v[:end] + "…"
		}
		return v
	}
	return v
}

// nested: the list is inside another list's rows, so its length differs per row.
func nested(path string) bool { return strings.Contains(path, "[]") }

// empty: the web app needs null and "" to be there, an assistant does not.
// false, 0 and an empty list say something and stay.
func empty(v any) bool {
	switch v := v.(type) {
	case nil:
		return true
	case string:
		return v == ""
	case map[string]any:
		return len(v) == 0
	}
	return false
}

// isLine: the points of a chart line, {"t": time, "v": value}.
func isLine(list []any) bool {
	if len(list) == 0 {
		return false
	}
	for _, at := range []int{0, len(list) - 1} {
		point, ok := list[at].(map[string]any)
		if !ok || len(point) != 2 {
			return false
		}
		if _, ok := point["t"].(json.Number); !ok {
			return false
		}
		if _, ok := point["v"]; !ok {
			return false
		}
	}
	return true
}

// thin keeps n points: of each of n spans the one furthest from the line's
// average, so a spike and a drop to zero both survive.
func thin(line []any, n int) []any {
	sum := 0.0
	for _, point := range line {
		sum += height(point)
	}
	mean := sum / float64(len(line))
	out := make([]any, 0, n)
	for i := range n {
		span := line[i*len(line)/n : (i+1)*len(line)/n]
		best := span[0]
		for _, point := range span {
			if math.Abs(height(point)-mean) > math.Abs(height(best)-mean) {
				best = point
			}
		}
		out = append(out, best)
	}
	return out
}

func height(point any) float64 {
	object, _ := point.(map[string]any)
	number, _ := object["v"].(json.Number)
	v, _ := number.Float64()
	return v
}
