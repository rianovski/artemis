package artemis

import (
	"reflect"
	"testing"
)

func TestPodImagesOrderByContainerWithoutRepeats(t *testing.T) {
	l := func(pod, container, image string) Sample {
		return Sample{Labels: map[string]string{"namespace": "ns", "pod": pod, "container": container, "image_spec": image}}
	}
	got := podImages([]Sample{
		l("api", "sidecar", "envoyproxy/envoy:v1.30"), l("api", "app", "eclipse-temurin:21-jre"),
		l("api", "init", "eclipse-temurin:21-jre"), l("web", "nginx", ""), l("db", "pg", "postgres:16"),
	})
	want := map[string][]string{
		"ns/api": {"eclipse-temurin:21-jre", "envoyproxy/envoy:v1.30"},
		"ns/db":  {"postgres:16"},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("podImages = %v", got)
	}
}

func TestPodReasonNamesTheMostTellingCause(t *testing.T) {
	l := func(pod, reason string, v float64) Sample {
		return Sample{Labels: map[string]string{"namespace": "ns", "pod": pod, "reason": reason}, Value: v}
	}
	got := podReason(
		[]Sample{l("pull", "ImagePullBackOff", 1), l("crash", "CrashLoopBackOff", 1), l("old", "ContainerCreating", 0)},
		[]Sample{l("evicted", "Evicted", 1), l("crash", "NodeLost", 1)},
		[]Sample{{Labels: map[string]string{"namespace": "ns", "pod": "pending"}, Value: 1}},
		[]Sample{l("oom", "OOMKilled", 1), l("job", "Completed", 1)},
	)
	want := map[string]string{"ns/pull": "ImagePullBackOff", "ns/crash": "CrashLoopBackOff", "ns/evicted": "Evicted", "ns/pending": "Unschedulable", "ns/oom": "OOMKilled"}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("podReason = %v", got)
	}
}
