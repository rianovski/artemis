package artemis

import (
	"strings"
	"testing"
)

func TestNotebookExcerptIsTheFirstNote(t *testing.T) {
	n := Notebook{Cells: []NotebookCell{{Type: "metric", Text: "Error rate"}, {Type: "text", Text: " \n"}, {Type: "text", Text: strings.Repeat("é", 500)}}}
	if got := n.Excerpt(); got != strings.Repeat("é", excerptRunes) {
		t.Fatalf("excerpt = %d runes", len([]rune(got)))
	}
	if got := (Notebook{}).Blocks(); got == nil || len(got) != 0 {
		t.Fatalf("blocks of an empty notebook = %#v, want an empty list", got)
	}
}
