package httpapi

import (
	"archive/zip"
	"context"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"os"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// MobileSymbolsRoutes is where the Artemis Mobile SDK's build tooling sends a
// release build's debug files, with the app's own key (X-Artemis-App-Key):
//
//	POST /api/public/artemis/mobile/symbols?type=r8&build=<id>    mapping.txt, raw or gzipped
//	POST /api/public/artemis/mobile/symbols?type=dsym&build=<id>  a zip of the build's .dSYM bundles
//
// The key decides the app; nothing in the request can name another. The key
// is in every app binary, so the worst a holder can do is replace that app's
// debug files for a build, which only changes how its own stacks read.
var MobileSymbolsRoutes = []string{"/api/public/artemis/mobile/symbols"}

const mobileSymbolsConcurrent = 2

// MobileSymbolKeys names the app of a key.
type MobileSymbolKeys interface {
	MobileAppOfKey(ctx context.Context, key string) (string, error)
}

// MobileSymbolStore keeps the files.
type MobileSymbolStore interface {
	StoreMapping(app, build string, body io.Reader) error
	StoreDsyms(app, build string, zr *zip.Reader) error
}

type MobileSymbolsHandler struct {
	keys  MobileSymbolKeys
	store MobileSymbolStore
	slots chan struct{}
}

func NewMobileSymbolsHandler(keys MobileSymbolKeys, store MobileSymbolStore) *MobileSymbolsHandler {
	return &MobileSymbolsHandler{keys: keys, store: store, slots: make(chan struct{}, mobileSymbolsConcurrent)}
}

func (h *MobileSymbolsHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		writeMethodNotAllowed(w, "POST")
		return
	}
	kind, build := r.URL.Query().Get("type"), r.URL.Query().Get("build")
	if kind != "r8" && kind != "dsym" {
		writeJSON(w, r, http.StatusBadRequest, map[string]string{"error": "type must be r8 or dsym"})
		return
	}
	if !artemis.ValidSymbolBuild(build) {
		writeJSON(w, r, http.StatusBadRequest, map[string]string{"error": artemis.ErrSymbolBuild.Error()[len("artemis: "):]})
		return
	}
	if r.ContentLength > artemis.SymbolUploadMaxBytes {
		writeJSON(w, r, http.StatusRequestEntityTooLarge, map[string]string{"error": "upload larger than 512 MB"})
		return
	}
	app, err := h.keys.MobileAppOfKey(r.Context(), r.Header.Get("X-Artemis-App-Key"))
	switch {
	case errors.Is(err, artemis.ErrUnknownAppKey):
		writeJSON(w, r, http.StatusUnauthorized, map[string]string{"error": "unknown or revoked app key"})
		return
	case err != nil:
		h.fail(w, r, err)
		return
	}
	select {
	case h.slots <- struct{}{}:
		defer func() { <-h.slots }()
	default:
		w.Header().Set("Retry-After", "30")
		writeJSON(w, r, http.StatusServiceUnavailable, map[string]string{"error": "busy, try again shortly"})
		return
	}
	// Spooled to disk first: a zip needs random access, and a mapping is
	// checked before it replaces an older upload.
	tmp, err := os.CreateTemp("", "artemis-symbols-*")
	if err != nil {
		h.fail(w, r, err)
		return
	}
	defer os.Remove(tmp.Name())
	defer tmp.Close()
	n, err := io.Copy(tmp, io.LimitReader(r.Body, artemis.SymbolUploadMaxBytes+1))
	switch {
	case err != nil:
		writeJSON(w, r, http.StatusBadRequest, map[string]string{"error": "the upload was cut off"})
		return
	case n > artemis.SymbolUploadMaxBytes:
		writeJSON(w, r, http.StatusRequestEntityTooLarge, map[string]string{"error": "upload larger than 512 MB"})
		return
	}
	if _, err := tmp.Seek(0, io.SeekStart); err != nil {
		h.fail(w, r, err)
		return
	}
	if kind == "r8" {
		err = h.store.StoreMapping(app, build, tmp)
	} else {
		var zr *zip.Reader
		if zr, err = zip.NewReader(tmp, n); err != nil {
			err = artemis.ErrSymbolContent
		} else {
			err = h.store.StoreDsyms(app, build, zr)
		}
	}
	switch {
	case errors.Is(err, artemis.ErrSymbolContent):
		msg := "no R8 mapping in the upload (send app/build/outputs/mapping/<variant>/mapping.txt)"
		if kind == "dsym" {
			msg = "no dSYM in the upload (send a zip of the build's .dSYM bundles)"
		}
		writeJSON(w, r, http.StatusBadRequest, map[string]string{"error": msg})
		return
	case err != nil:
		h.fail(w, r, err)
		return
	}
	slog.Default().InfoContext(r.Context(), "mobile debug files uploaded",
		slog.String("app", app), slog.String("type", kind), slog.String("build", build), slog.Int64("bytes", n))
	writeJSON(w, r, http.StatusCreated, map[string]any{"app": app, "type": kind, "build": build, "bytes": n,
		"received_at": time.Now().UTC().Format(time.RFC3339)})
}

// fail answers 500 without the cause, which is logged.
func (h *MobileSymbolsHandler) fail(w http.ResponseWriter, r *http.Request, err error) {
	slog.Default().WarnContext(r.Context(), "mobile debug file upload failed", slog.String("cause", err.Error()))
	writeJSON(w, r, http.StatusInternalServerError, map[string]string{"error": "the upload could not be stored, try again later"})
}
