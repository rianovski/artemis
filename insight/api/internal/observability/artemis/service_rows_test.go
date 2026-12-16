package artemis

import "testing"

func TestEndpointRowsRankByTotalTimeAndKeepQuietOperations(t *testing.T) {
	s := func(name string, v float64) Sample {
		return Sample{Labels: map[string]string{"span_name": name}, Value: v}
	}
	samples := map[string][]Sample{
		"ep_rps":      {s("GET /fast", 40)},
		"ep_requests": {s("GET /fast", 12000), s("GET /slow", 300), s("GET /gone", 0.1)},
		"ep_errors":   {s("GET /slow", 4)},
		"ep_time":     {s("GET /fast", 120), s("GET /slow", 900)},
	}
	rows := endpointRows(samples, map[string]float64{}, map[string]float64{}, map[string]float64{}, map[string]float64{}, map[string]float64{}, nil)
	if len(rows) != 2 || rows[0].Name != "GET /slow" || rows[1].Name != "GET /fast" {
		t.Fatalf("rows: %+v", rows)
	}
	if rows[0].RPS != nil || *rows[0].Errors != 4 || *rows[0].TotalSeconds != 900 {
		t.Fatalf("quiet operation: %+v", rows[0])
	}
	if *rows[1].Errors != 0 {
		t.Fatalf("no error series means no errors: %+v", rows[1])
	}
}

func TestErrorShareIsPercentOfCallsPerPoint(t *testing.T) {
	got := errorShare([]Point{{T: 2, V: 10}, {T: 1, V: 4}, {T: 3, V: 0}}, []Point{{T: 2, V: 1}})
	if len(got) != 2 || got[0].T != 1 || got[0].V != 0 || got[1].V != 10 {
		t.Fatalf("share: %+v", got)
	}
}
