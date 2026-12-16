package artemis

import "testing"

func TestFoldJobRunsMakesOneLinePerCronJob(t *testing.T) {
	pod := func(name string, pts ...Point) Series {
		return Series{Labels: map[string]string{"namespace": "ns", "pod": name}, Points: pts}
	}
	got := foldJobRuns([]Series{
		pod("be-job-10m-29910740-wf67z", Point{T: 1, V: 1}, Point{T: 2, V: 2}),
		pod("api-7c9d8f6b5-x2k4q", Point{T: 1, V: 5}),
		pod("be-job-10m-29910750-qfp2l", Point{T: 2, V: 3}, Point{T: 3, V: 4}),
	})
	if len(got) != 2 {
		t.Fatalf("want the api pod and one job line, got %d series", len(got))
	}
	byName := map[string]Series{}
	for _, s := range got {
		byName[s.Labels["pod"]] = s
	}
	if _, ok := byName["api-7c9d8f6b5-x2k4q"]; !ok {
		t.Fatalf("a deployment's pod keeps its name, got %v", got)
	}
	job := byName["be-job-10m (runs)"]
	if job.Labels["namespace"] != "ns" {
		t.Fatalf("job line labels = %v", job.Labels)
	}
	want := []Point{{T: 1, V: 1}, {T: 2, V: 5}, {T: 3, V: 4}}
	if len(job.Points) != len(want) {
		t.Fatalf("job points = %v", job.Points)
	}
	for i, p := range want {
		if job.Points[i] != p {
			t.Fatalf("job points = %v, want %v", job.Points, want)
		}
	}
}
