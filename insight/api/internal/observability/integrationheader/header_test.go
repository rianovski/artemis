package integrationheader

import (
	"net/http"
	"testing"
)

func TestTheSecretTravelsInTheIntegrationHeader(t *testing.T) {
	sent := http.Header{}
	Set(sent, "s")
	if sent.Get("X-Artemis-Integration-Secret") != "s" || Get(sent) != "s" {
		t.Fatalf("headers = %v", sent)
	}
	other := http.Header{}
	other.Set("X-Integration-Secret", "old")
	if Get(other) != "" {
		t.Fatal("only the named header is read")
	}
}
