package paddock

import (
	"errors"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"testing"
	"time"
)

// TestExercise posts one of everything; clients/test.sh points it at a capture
// server via DUMPS_PORT. Without a listener the posts fail silently, which is
// itself the "never breaks the host" check.
func TestExercise(t *testing.T) {
	if os.Getenv("PADDOCK_EXERCISE") == "log" {
		slog.New(SlogHandler()).Warn("remote slow 12 password=hunter2")
		Flush()
		return
	}
	Dump(map[string]any{"a": 1}, Label("lbl"), Color("green"), Request("/x"))
	Dump(make(chan int), Label("unencodable"))
	stop := Measure("work")
	stop()
	Query("select * from users where id = ?", []any{1}, 12*time.Millisecond)
	h := Middleware(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(201) }))
	h.ServeHTTP(httptest.NewRecorder(), httptest.NewRequest("GET", "/hello?x=1", nil))
	func() { defer Recover(); panic("boom") }()
	Capture(errors.New("plain error"))
	slog.New(SlogHandler()).Warn("slow", "ms", 12)
	Flush()
}
