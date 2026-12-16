package httpapi

import (
	"archive/zip"
	"bytes"
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type symbolKeys map[string]string

func (k symbolKeys) MobileAppOfKey(_ context.Context, key string) (string, error) {
	if app, ok := k[key]; ok {
		return app, nil
	}
	return "", artemis.ErrUnknownAppKey
}

type symbolStore struct{ got []string }

func (s *symbolStore) StoreMapping(app, build string, body io.Reader) error {
	b, _ := io.ReadAll(body)
	if !strings.Contains(string(b), " -> ") {
		return artemis.ErrSymbolContent
	}
	s.got = append(s.got, "r8:"+app+":"+build)
	return nil
}

func (s *symbolStore) StoreDsyms(app, build string, zr *zip.Reader) error {
	s.got = append(s.got, "dsym:"+app+":"+build+":"+zr.File[0].Name)
	return nil
}

func symbolUpload(h http.Handler, query, key string, body []byte) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, MobileSymbolsRoutes[0]+query, bytes.NewReader(body))
	if key != "" {
		req.Header.Set("X-Artemis-App-Key", key)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

func TestDebugFilesGoToTheAppOfTheKey(t *testing.T) {
	store := &symbolStore{}
	h := NewMobileSymbolsHandler(symbolKeys{"aem_orders": "orders"}, store)
	if rec := symbolUpload(h, "?type=r8&build=1207", "aem_orders", []byte("a.B -> a:\n")); rec.Code != http.StatusCreated {
		t.Fatalf("r8: %d %s", rec.Code, rec.Body.String())
	}
	var zipped bytes.Buffer
	zw := zip.NewWriter(&zipped)
	f, _ := zw.Create("Orders.app.dSYM/Contents/Resources/DWARF/Orders")
	f.Write([]byte("dwarf"))
	zw.Close()
	if rec := symbolUpload(h, "?type=dsym&build=1207", "aem_orders", zipped.Bytes()); rec.Code != http.StatusCreated {
		t.Fatalf("dsym: %d %s", rec.Code, rec.Body.String())
	}
	if strings.Join(store.got, ",") != "r8:orders:1207,dsym:orders:1207:Orders.app.dSYM/Contents/Resources/DWARF/Orders" {
		t.Fatalf("stored %v", store.got)
	}
}

func TestADebugFileUploadIsRefusedWithoutAKnownKeyOrAValidRequest(t *testing.T) {
	store := &symbolStore{}
	h := NewMobileSymbolsHandler(symbolKeys{"aem_orders": "orders"}, store)
	for _, c := range []struct {
		query, key, body string
		code             int
	}{
		{"?type=r8&build=1", "", "a.B -> a:", http.StatusUnauthorized},
		{"?type=r8&build=1", "aem_other", "a.B -> a:", http.StatusUnauthorized},
		{"?type=apk&build=1", "aem_orders", "x", http.StatusBadRequest},
		{"?type=r8&build=../1", "aem_orders", "a.B -> a:", http.StatusBadRequest},
		{"?type=r8&build=1", "aem_orders", "not a mapping", http.StatusBadRequest},
		{"?type=dsym&build=1", "aem_orders", "not a zip", http.StatusBadRequest},
	} {
		if rec := symbolUpload(h, c.query, c.key, []byte(c.body)); rec.Code != c.code {
			t.Errorf("%s key=%q: %d, want %d", c.query, c.key, rec.Code, c.code)
		}
	}
	get := httptest.NewRecorder()
	h.ServeHTTP(get, httptest.NewRequest(http.MethodGet, MobileSymbolsRoutes[0], nil))
	if get.Code != http.StatusMethodNotAllowed {
		t.Errorf("GET: %d", get.Code)
	}
	if len(store.got) != 0 {
		t.Fatalf("a refused upload was stored: %v", store.got)
	}
}
