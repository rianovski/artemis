package integrationheader

import (
	"net/http"
	"testing"
)

func TestTheSecretTravelsInTheConsoleHeader(t *testing.T) {
	sent := http.Header{}
	Set(sent, "s")
	if sent.Get("X-Artemis Insight-Integration-Secret") != "s" || Get(sent) != "s" {
		t.Fatalf("headers = %v", sent)
	}
	legacy := http.Header{}
	legacy.Set("X-Standby-Integration-Secret", "old")
	if Get(legacy) != "" {
		t.Fatal("the pre-rename header is no longer accepted")
	}
}
