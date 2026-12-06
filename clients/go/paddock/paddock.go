// Copyright (c) 2026 Shafer LLC. MIT License (see LICENSE-MIT in the repo root).

// Package paddock sends dumps, timers, queries, requests, logs and errors to
// Paddock's debug tools. No dependencies; nothing here ever panics or blocks
// the host app for more than a second (except Pause dumps, which wait for
// Continue on purpose).
//
//	paddock.Dump(order, paddock.Label("order"), paddock.Color("green"))
//	defer paddock.Measure("checkout")()
//	http.ListenAndServe(":8080", paddock.Middleware(mux))
//	defer paddock.Recover()
//
// Env: DUMPS_HOST / DUMPS_PORT (default 127.0.0.1:9912), PADDOCK_TRACES_PORT
// (default 4318, for errors), PADDOCK_SITE (default: program name).
package paddock

import (
	"bytes"
	"context"
	"crypto/rand"
	"database/sql/driver"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

// Async queues events on one background worker (in order, dropping when 256
// are waiting) instead of posting inline. Set false to post synchronously.
var Async = true

// Site overrides the site name on every event.
var Site string

var queue = make(chan func(), 256)

func init() {
	go func() {
		for f := range queue {
			f()
		}
	}()
}

func env(k, d string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return d
}

func site() string {
	if Site != "" {
		return Site
	}
	if s := os.Getenv("PADDOCK_SITE"); s != "" {
		return s
	}
	return filepath.Base(os.Args[0])
}

// Environment is the PADDOCK_ENV / APP_ENV tag, normalised: local | staging | production | custom.
func Environment() string {
	e := strings.ToLower(strings.TrimSpace(env("PADDOCK_ENV", os.Getenv("APP_ENV"))))
	switch e {
	case "prod":
		e = "production"
	case "stage":
		e = "staging"
	case "", "dev", "development", "testing":
		e = "local"
	}
	if len(e) > 32 || strings.Trim(e, "abcdefghijklmnopqrstuvwxyz0123456789._-") != "" {
		return "local"
	}
	return e
}

// remote is the PADDOCK_INGEST_URL base when PADDOCK_INGEST_URL and PADDOCK_INGEST_TOKEN are both set.
func remote() string {
	if u, t := os.Getenv("PADDOCK_INGEST_URL"), os.Getenv("PADDOCK_INGEST_TOKEN"); u != "" && t != "" {
		return strings.TrimRight(u, "/")
	}
	return ""
}

func dumpsURL() string {
	if r := remote(); r != "" {
		return r + "/dumps"
	}
	return "http://" + env("DUMPS_HOST", "127.0.0.1") + ":" + env("DUMPS_PORT", "9912") + "/"
}

func envelopeURL() string {
	if r := remote(); r != "" {
		return r + "/api/1/envelope/"
	}
	return "http://" + env("DUMPS_HOST", "127.0.0.1") + ":" + env("PADDOCK_TRACES_PORT", "4318") + "/api/1/envelope/"
}

func post(url, ctype string, body []byte, timeout time.Duration) {
	defer func() { _ = recover() }()
	c := &http.Client{Timeout: timeout}
	req, err := http.NewRequest("POST", url, bytes.NewReader(body))
	if err != nil {
		return
	}
	req.Header.Set("Content-Type", ctype)
	req.Header.Set("X-Paddock-Env", Environment())
	if remote() != "" {
		req.Header.Set("Authorization", "Bearer "+os.Getenv("PADDOCK_INGEST_TOKEN"))
	}
	resp, err := c.Do(req)
	if err == nil {
		resp.Body.Close()
	}
}

func marshal(m map[string]any) []byte {
	b, err := json.Marshal(m)
	if err != nil { // unencodable value (chan, func, cycle): fall back to its text
		m["value"] = fmt.Sprintf("%+v", m["value"])
		b, _ = json.Marshal(m)
	}
	return b
}

func send(m map[string]any, timeout time.Duration) {
	sendTo(dumpsURL, m, timeout)
}

func sendTo(url func() string, m map[string]any, timeout time.Duration) {
	if _, ok := m["site"]; !ok {
		m["site"] = site()
	}
	if _, ok := m["environment"]; !ok {
		m["environment"] = Environment()
	}
	if r := os.Getenv("PADDOCK_RELEASE"); r != "" {
		m["release"] = r
	}
	b := marshal(m)
	do := func() { post(url(), "application/json", b, timeout) }
	if Async && timeout <= time.Second {
		select {
		case queue <- do:
		default: // queue full: drop rather than block the app
		}
		return
	}
	do()
}

// Log sends one log line. Remote (PADDOCK_INGEST_URL + token): POST <url>/logs, secrets are
// masked by the daemon. Local: a dump labelled "log:LEVEL". level: error|warning|info|debug|critical.
func Log(level, message string) {
	defer func() { _ = recover() }()
	level = strings.ToLower(level)
	if remote() == "" {
		color := "gray"
		switch level {
		case "error", "critical":
			color = "red"
		case "warning", "warn":
			color = "orange"
		}
		Dump(map[string]any{"message": message, "context": map[string]any{}}, Label("log:"+strings.ToUpper(level)), Color(color))
		return
	}
	if r := []rune(message); len(r) > 4000 {
		message = string(r[:4000])
	}
	m := map[string]any{"level": level, "message": message, "logger": nil, "time": time.Now().UnixMilli()}
	sendTo(func() string { return remote() + "/logs" }, m, time.Second)
}

// Flush waits (up to 2s) for queued events to be posted. Call before exit.
func Flush() {
	done := make(chan struct{})
	select {
	case queue <- func() { close(done) }:
	case <-time.After(time.Second):
		return
	}
	select {
	case <-done:
	case <-time.After(2 * time.Second):
	}
}

// Option tweaks a Dump.
type Option func(map[string]any)

func Label(s string) Option   { return func(m map[string]any) { m["label"] = s } }
func Color(s string) Option   { return func(m map[string]any) { m["color"] = s } }
func Screen(s string) Option  { return func(m map[string]any) { m["screen"] = s } }
func Request(s string) Option { return func(m map[string]any) { m["request"] = s } }

// Pause holds this call until you click Continue in the Dumps page (max 65s).
func Pause() Option { return func(m map[string]any) { m["pause"] = true } }

// Dump shows value in the Dumps page.
func Dump(value any, opts ...Option) {
	defer func() { _ = recover() }()
	m := map[string]any{"type": "dump", "value": value}
	for _, o := range opts {
		o(m)
	}
	t := time.Second
	if m["pause"] == true {
		t = 65 * time.Second
	}
	send(m, t)
}

func nowMs() float64 { return float64(time.Now().UnixNano()) / 1e6 }

func timer(name, action string) {
	var ms runtime.MemStats
	runtime.ReadMemStats(&ms)
	send(map[string]any{"type": "measure", "name": name, "action": action, "time_ms": nowMs(), "memory": ms.HeapAlloc}, time.Second)
}

// Measure starts a timer; call the returned func to stop it.
func Measure(name string) func() {
	defer func() { _ = recover() }()
	timer(name, "start")
	return func() { timer(name, "stop") }
}

// Query records one SQL query (shows in Queries, flags N+1 and slow ones).
func Query(q string, bindings []any, d time.Duration) {
	defer func() { _ = recover() }()
	m := map[string]any{"type": "query", "sql": q, "bindings": bindings, "time_ms": float64(d) / 1e6}
	if _, f, l, ok := runtime.Caller(1); ok {
		m["file"], m["line"] = f, l
	}
	send(m, time.Second)
}

// ---- net/http ---------------------------------------------------------------

type statusWriter struct {
	http.ResponseWriter
	status int
}

func (w *statusWriter) WriteHeader(c int)           { w.status = c; w.ResponseWriter.WriteHeader(c) }
func (w *statusWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }
func (w *statusWriter) Flush() {
	if f, ok := w.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

// Middleware posts a `request` event (method, url, status, time_ms) per request.
func Middleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		start := time.Now()
		sw := &statusWriter{ResponseWriter: w, status: 200}
		defer func() {
			send(map[string]any{"type": "request", "method": r.Method, "url": r.URL.RequestURI(), "request": r.URL.RequestURI(),
				"status": sw.status, "time_ms": float64(time.Since(start)) / 1e6}, time.Second)
		}()
		next.ServeHTTP(sw, r)
	})
}

// ---- database/sql -----------------------------------------------------------

// WrapDriver returns a driver that times every Exec/Query and reports it.
//
//	sql.Register("pg+paddock", paddock.WrapDriver(pqDriver))
//	db, _ := sql.Open("pg+paddock", dsn)
func WrapDriver(d driver.Driver) driver.Driver { return wDriver{d} }

type wDriver struct{ driver.Driver }

func (d wDriver) Open(name string) (driver.Conn, error) {
	c, err := d.Driver.Open(name)
	if err != nil {
		return nil, err
	}
	return &wConn{Conn: c}, nil
}

type wConn struct{ driver.Conn }

func args(a []driver.NamedValue) []any {
	out := make([]any, len(a))
	for i, v := range a {
		out[i] = v.Value
	}
	return out
}

func record(q string, a []driver.NamedValue, start time.Time) {
	send(map[string]any{"type": "query", "sql": q, "bindings": args(a), "time_ms": float64(time.Since(start)) / 1e6}, time.Second)
}

func (c *wConn) QueryContext(ctx context.Context, q string, a []driver.NamedValue) (driver.Rows, error) {
	qc, ok := c.Conn.(driver.QueryerContext)
	if !ok {
		return nil, driver.ErrSkip
	}
	t := time.Now()
	defer record(q, a, t)
	return qc.QueryContext(ctx, q, a)
}

func (c *wConn) ExecContext(ctx context.Context, q string, a []driver.NamedValue) (driver.Result, error) {
	ec, ok := c.Conn.(driver.ExecerContext)
	if !ok {
		return nil, driver.ErrSkip
	}
	t := time.Now()
	defer record(q, a, t)
	return ec.ExecContext(ctx, q, a)
}

func (c *wConn) Prepare(q string) (driver.Stmt, error) {
	s, err := c.Conn.Prepare(q)
	if err != nil {
		return nil, err
	}
	return &wStmt{Stmt: s, q: q}, nil
}

// PrepareContext keeps context-aware drivers on their native path.
func (c *wConn) PrepareContext(ctx context.Context, q string) (driver.Stmt, error) {
	if pc, ok := c.Conn.(driver.ConnPrepareContext); ok {
		s, err := pc.PrepareContext(ctx, q)
		if err != nil {
			return nil, err
		}
		return &wStmt{Stmt: s, q: q}, nil
	}
	return c.Prepare(q)
}

type wStmt struct {
	driver.Stmt
	q string
}

func named(v []driver.Value) []driver.NamedValue {
	n := make([]driver.NamedValue, len(v))
	for i, x := range v {
		n[i] = driver.NamedValue{Ordinal: i + 1, Value: x}
	}
	return n
}

func (s *wStmt) Exec(v []driver.Value) (driver.Result, error) {
	defer record(s.q, named(v), time.Now())
	return s.Stmt.Exec(v) //nolint:staticcheck
}

func (s *wStmt) Query(v []driver.Value) (driver.Rows, error) {
	defer record(s.q, named(v), time.Now())
	return s.Stmt.Query(v) //nolint:staticcheck
}

// ---- errors -----------------------------------------------------------------

func frames(skip int) []map[string]any {
	pcs := make([]uintptr, 64)
	n := runtime.Callers(skip, pcs)
	it := runtime.CallersFrames(pcs[:n])
	var out []map[string]any
	for {
		f, more := it.Next()
		out = append(out, map[string]any{"filename": f.File, "lineno": f.Line, "function": f.Function,
			"in_app": !strings.HasPrefix(f.Function, "runtime.") && !strings.HasPrefix(f.Function, "net/http.") && !strings.HasPrefix(f.Function, "testing.")})
		if !more {
			break
		}
	}
	for i, j := 0, len(out)-1; i < j; i, j = i+1, j-1 { // Sentry wants oldest first
		out[i], out[j] = out[j], out[i]
	}
	return out
}

func postEvent(typ, value, level string, fr []map[string]any) {
	defer func() { _ = recover() }()
	id := make([]byte, 16)
	_, _ = rand.Read(id)
	eid := hex.EncodeToString(id)
	ev, _ := json.Marshal(map[string]any{"event_id": eid, "timestamp": time.Now().UTC().Format(time.RFC3339Nano), "platform": "go", "level": level, "environment": Environment(), "release": os.Getenv("PADDOCK_RELEASE"),
		"server_name": site(), "exception": map[string]any{"values": []any{map[string]any{"type": typ, "value": value, "stacktrace": map[string]any{"frames": fr}}}}})
	hdr, _ := json.Marshal(map[string]any{"event_id": eid, "sent_at": time.Now().UTC().Format(time.RFC3339)})
	body := string(hdr) + "\n{\"type\":\"event\"}\n" + string(ev) + "\n"
	post(envelopeURL(), "application/x-sentry-envelope", []byte(body), time.Second)
}

// Capture reports err (with the caller's stack) to the Errors page.
func Capture(err error) {
	if err != nil {
		postEvent(fmt.Sprintf("%T", err), err.Error(), "error", frames(3))
	}
}

// Recover is for `defer paddock.Recover()`: it reports a panic with its real
// stack and swallows it (use RecoverRepanic to keep crashing).
func Recover() { recoverImpl(recover(), false) }

// RecoverRepanic reports a panic then re-panics.
func RecoverRepanic() { recoverImpl(recover(), true) }

func recoverImpl(r any, repanic bool) {
	if r == nil {
		return
	}
	postEvent(fmt.Sprintf("%T", r), fmt.Sprint(r), "fatal", frames(4))
	if repanic {
		panic(r)
	}
}

// ---- log/slog ---------------------------------------------------------------

type handler struct {
	attrs []slog.Attr
	group string
}

// SlogHandler forwards records to the Dumps page (label "log:LEVEL"), or to POST /logs when remote.
//
//	slog.SetDefault(slog.New(paddock.SlogHandler()))
func SlogHandler() slog.Handler { return &handler{} }

func (h *handler) Enabled(context.Context, slog.Level) bool { return true }
func (h *handler) WithAttrs(a []slog.Attr) slog.Handler {
	return &handler{attrs: append(append([]slog.Attr{}, h.attrs...), a...), group: h.group}
}
func (h *handler) WithGroup(n string) slog.Handler {
	return &handler{attrs: h.attrs, group: h.group + n + "."}
}
func (h *handler) Handle(_ context.Context, r slog.Record) error {
	ctx := map[string]any{}
	for _, a := range h.attrs {
		ctx[a.Key] = a.Value.Any()
	}
	r.Attrs(func(a slog.Attr) bool { ctx[h.group+a.Key] = a.Value.Any(); return true })
	color := "gray"
	switch {
	case r.Level >= slog.LevelError:
		color = "red"
	case r.Level >= slog.LevelWarn:
		color = "orange"
	}
	if remote() != "" {
		msg := r.Message
		for k, v := range ctx {
			msg += fmt.Sprintf(" %s=%v", k, v)
		}
		lv := "debug"
		switch {
		case r.Level >= slog.LevelError:
			lv = "error"
		case r.Level >= slog.LevelWarn:
			lv = "warning"
		case r.Level >= slog.LevelInfo:
			lv = "info"
		}
		Log(lv, msg)
		return nil
	}
	Dump(map[string]any{"message": r.Message, "context": ctx}, Label("log:"+r.Level.String()), Color(color))
	return nil
}
