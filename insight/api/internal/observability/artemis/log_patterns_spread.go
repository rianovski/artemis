package artemis

import (
	"context"
	"fmt"
	"math"
	"time"
)

// A busy application writes maxPatternLines lines in minutes. Read alone, the
// newest say nothing about the rest of the range: every pattern looks as if
// it had just begun. So the range is read in patternBuckets slices, some
// lines of each, and a line counts for as many as its slice holds per line
// read.

const (
	patternSliceLines = 150
	// patternSpreadTime is what counting and reading the slices may take
	// before the newest lines have to do.
	patternSpreadTime = 15 * time.Second
)

// patternSpread is lines from every slice of [start, start+buckets*width).
type patternSpread struct {
	lines   []LogLine
	weights []float64 // per slice
	total   int
	start   time.Time
	width   time.Duration
}

// spreadPatternLines reads some lines of every slice of the range.
func (s *Service) spreadPatternLines(ctx context.Context, selector string, end time.Time, d time.Duration) (*patternSpread, error) {
	width := (d / patternBuckets).Truncate(time.Second)
	if width <= 0 {
		return nil, fmt.Errorf("artemis: %s is too short to read in slices", d)
	}
	ctx, cancel := context.WithTimeout(ctx, patternSpreadTime)
	defer cancel()
	out := &patternSpread{weights: make([]float64, patternBuckets), start: end.Add(-width * patternBuckets), width: width}
	// Counted one by one: the points of a chart fall on multiples of its
	// step, not on the slices.
	query := fmt.Sprintf("sum(count_over_time(%s [%s]))", selector, promDuration(width))
	counts, read := make([]float64, patternBuckets), make([][]LogLine, patternBuckets)
	jobs := []func(context.Context) error{}
	for i := range counts {
		jobs = append(jobs, func(ctx context.Context) error {
			from := out.start.Add(time.Duration(i) * width)
			counted, err := s.lt.LokiVector(ctx, query, from.Add(width))
			if err != nil {
				return err
			}
			for _, sample := range counted {
				counts[i] += sample.Value
			}
			if counts[i] == 0 {
				return nil
			}
			streams, err := s.lt.LokiStreams(ctx, selector, from, from.Add(width), patternSliceLines)
			read[i] = toLines(streams)
			return err
		})
	}
	if err := mobileJobs(ctx, jobs); err != nil {
		return nil, err
	}
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	for i, lines := range read {
		if len(lines) == 0 {
			continue
		}
		out.weights[i] = max(1, counts[i]/float64(len(lines)))
		out.total += int(math.Round(out.weights[i] * float64(len(lines))))
		out.lines = append(out.lines, lines...)
	}
	return out, nil
}
