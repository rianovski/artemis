// Command artemis-insight serves Artemis Insight: the web app, its sign-in
// and the observability API over the Artemis/Artemis stack.
//
//	ARTEMIS_DATABASE_URL     Postgres, e.g. postgres://insight:pw@localhost:5432/insight?sslmode=disable
//	ARTEMIS_LISTEN           default :8080
//	ARTEMIS_WEB_DIR          the built web app (web/dist); "" serves the API only
//	ARTEMIS_PUBLIC_URL       e.g. https://insight.example.com (OIDC redirect, secure cookies)
//	ARTEMIS_ADMIN_USERNAME / ARTEMIS_ADMIN_PASSWORD   first administrator, created once
//	ARTEMIS_ENCRYPTION_KEY   32 bytes, base64: seals tokens of connected services
//	ARTEMIS_OIDC_*           optional SSO, see internal/auth/oidc.go
//	ARTEMIS_MCP              "false" turns off the MCP endpoint for AI assistants (/api/mcp)
//	ARTEMIS_QUERY_URL, ARTEMIS_QUERY_CLIENT_CERT/KEY   the hub's query route
package main

import (
	"context"
	"database/sql"
	"errors"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"

	"artemis-insight/internal/auth"
	"artemis-insight/internal/mcpserver"
	"artemis-insight/internal/observability"
)

func main() {
	slog.SetDefault(slog.New(slog.NewJSONHandler(os.Stdout, nil)))
	if err := run(); err != nil {
		slog.Error("artemis-insight stopped", slog.String("cause", err.Error()))
		os.Exit(1)
	}
}

func env(name, def string) string {
	if v := strings.TrimSpace(os.Getenv(name)); v != "" {
		return v
	}
	return def
}

func run() error {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	dsn := env("ARTEMIS_DATABASE_URL", "")
	if dsn == "" {
		return errors.New("ARTEMIS_DATABASE_URL is required")
	}
	// The observability module seals tokens with ENCRYPTION_KEY.
	if k := os.Getenv("ARTEMIS_ENCRYPTION_KEY"); k != "" && os.Getenv("ENCRYPTION_KEY") == "" {
		_ = os.Setenv("ENCRYPTION_KEY", k)
	}
	db, err := sql.Open("pgx", dsn)
	if err != nil {
		return err
	}
	defer db.Close()
	db.SetMaxOpenConns(30)
	if err := waitForDB(ctx, db); err != nil {
		return err
	}

	if err := auth.Migrate(ctx, db); err != nil {
		return err
	}
	svc := auth.New(db, auth.FromEnv(os.Getenv))
	if err := svc.Bootstrap(ctx); err != nil {
		return err
	}
	mod := observability.New(db, svc.Caller)
	if err := mod.Migrate(ctx); err != nil {
		return err
	}
	go mod.Run(ctx)
	warm := mod.StartWarmUp(ctx)

	mux := http.NewServeMux()
	svc.Register(mux)
	obs := mod.Handler()
	mux.Handle(observability.Path, obs)
	mux.Handle(observability.Path+"/", obs)
	mux.Handle("/api/public/", mod.PublicHandler())
	if mcp := mcpserver.New(svc, obs, os.Getenv); mcp != nil {
		mux.Handle(mcpserver.Path, mcp)
		slog.Info("mcp: AI assistants may connect", slog.String("path", mcpserver.Path))
	}
	// Assistants look for an OAuth server here after a refused token; the web
	// app's index.html would read as a broken one.
	for _, p := range mcpserver.DiscoveryPaths {
		mux.Handle(p, http.NotFoundHandler())
	}
	mux.HandleFunc("GET /healthz", func(w http.ResponseWriter, _ *http.Request) { _, _ = w.Write([]byte("ok")) })
	mux.HandleFunc("GET /readyz", func(w http.ResponseWriter, _ *http.Request) {
		if warm != nil && !warm() {
			w.WriteHeader(http.StatusServiceUnavailable)
			_, _ = w.Write([]byte("warming up"))
			return
		}
		_, _ = w.Write([]byte("ready"))
	})
	mux.Handle("/api/", http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusNotFound)
		_, _ = w.Write([]byte(`{"error":"not found"}`))
	}))
	if dir := env("ARTEMIS_WEB_DIR", ""); dir != "" {
		mux.Handle("/", spa(dir))
	}

	srv := &http.Server{
		Addr:              env("ARTEMIS_LISTEN", ":8080"),
		Handler:           headers(auth.CSRF(mux)),
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute,
	}
	errc := make(chan error, 1)
	go func() {
		slog.Info("artemis-insight listening", slog.String("addr", srv.Addr))
		errc <- srv.ListenAndServe()
	}()
	select {
	case err := <-errc:
		return err
	case <-ctx.Done():
	}
	shutdown, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	return srv.Shutdown(shutdown)
}

func waitForDB(ctx context.Context, db *sql.DB) error {
	deadline := time.Now().Add(60 * time.Second)
	for {
		ping, cancel := context.WithTimeout(ctx, 3*time.Second)
		err := db.PingContext(ping)
		cancel()
		if err == nil {
			return nil
		}
		if time.Now().After(deadline) || ctx.Err() != nil {
			return err
		}
		slog.Info("waiting for the database", slog.String("cause", err.Error()))
		time.Sleep(2 * time.Second)
	}
}

// headers sets the security headers every answer carries.
func headers(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := w.Header()
		h.Set("X-Content-Type-Options", "nosniff")
		h.Set("Referrer-Policy", "same-origin")
		h.Set("X-Frame-Options", "DENY")
		next.ServeHTTP(w, r)
	})
}

// spa serves the built web app; unknown paths get index.html so the
// client-side router can answer them.
func spa(dir string) http.Handler {
	files := http.FileServer(http.Dir(dir))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		clean := filepath.Clean("/" + r.URL.Path)
		if info, err := os.Stat(filepath.Join(dir, clean)); err == nil && !info.IsDir() {
			if strings.HasPrefix(clean, "/assets/") {
				w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
			}
			files.ServeHTTP(w, r)
			return
		}
		w.Header().Set("Cache-Control", "no-cache")
		http.ServeFile(w, r, filepath.Join(dir, "index.html"))
	})
}
