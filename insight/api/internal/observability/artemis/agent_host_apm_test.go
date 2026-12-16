package artemis

import (
	"encoding/json"
	"testing"
)

func TestCleanHostApmTargets(t *testing.T) {
	got := cleanHostApmTargets([]HostApmTarget{
		{Kind: "pool", Name: "Telephony Api", On: true},
		{Kind: "unit", Name: "orders.service", Lang: "java"},
		{Kind: "unit", Name: "x.service", Lang: "ruby"},
		{Kind: "pool", Name: "bad'name"},
		{Kind: "disk", Name: "C"},
		{Kind: "container", Name: "docker:utt:app-rups-be-utt", Lang: "nodejs"},
	})
	if len(got) != 4 || got[2].Lang != "" || got[0].Name != "Telephony Api" || got[3].Name != "docker:utt:app-rups-be-utt" {
		t.Fatalf("got %+v", got)
	}
}

func TestHostApmAnswerIsSorted(t *testing.T) {
	if hostApmAnswer(nil) != nil {
		t.Fatal("no choice, no orders")
	}
	got := hostApmAnswer(map[string]HostApmChoice{"b": {On: true}, "a": {Lang: "java"}})
	raw, _ := json.Marshal(got)
	if string(raw) != `[{"name":"a","on":false,"lang":"java"},{"name":"b","on":true}]` {
		t.Fatalf("got %s", raw)
	}
}

func TestDecodeHostApmChoices(t *testing.T) {
	if c := decodeHostApmChoices("not json"); len(c) != 0 {
		t.Fatalf("got %v", c)
	}
	if c := decodeHostApmChoices(`{"TelephonyApi":{"on":true}}`); !c["TelephonyApi"].On {
		t.Fatalf("got %v", c)
	}
}
