package main

// Paddock Tinker runtime for Go (compiled next to the user's code).

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"runtime"
	"runtime/debug"
	"strconv"
	"strings"
	"time"
	"unsafe"
)

var pdStart = time.Now()

type pdMap = map[string]any

func pdEmit(t string, f pdMap) {
	f["t"] = t
	f["n"] = os.Getenv("PADDOCK_TINKER_NONCE")
	b, err := json.Marshal(f)
	if err == nil {
		fmt.Println(string(b))
	}
}

func pdNode(v reflect.Value, d int, seen map[uintptr]bool) pdMap {
	if !v.IsValid() {
		return pdMap{"k": "null"}
	}
	name := v.Type().String()
	if v.CanInterface() {
		switch x := v.Interface().(type) {
		case time.Time:
			return pdMap{"k": "datetime", "class": name, "iso": x.Format(time.RFC3339), "human": x.String()}
		case error:
			if x != nil {
				return pdStr(x.Error(), name)
			}
		}
	}
	switch v.Kind() {
	case reflect.Bool:
		return pdMap{"k": "bool", "v": v.Bool()}
	case reflect.Int, reflect.Int8, reflect.Int16, reflect.Int32, reflect.Int64:
		return pdInt(v.Int())
	case reflect.Uint, reflect.Uint8, reflect.Uint16, reflect.Uint32, reflect.Uint64, reflect.Uintptr:
		if v.Uint() < 1<<53 {
			return pdInt(int64(v.Uint()))
		}
		return pdMap{"k": "int", "v": 0, "s": strconv.FormatUint(v.Uint(), 10)}
	case reflect.Float32, reflect.Float64:
		f := v.Float()
		if f != f || f > 1e308 || f < -1e308 {
			return pdMap{"k": "float", "v": nil, "repr": fmt.Sprint(f)}
		}
		return pdMap{"k": "float", "v": f}
	case reflect.String:
		return pdStr(v.String(), "")
	case reflect.Func:
		return pdMap{"k": "closure", "file": name, "line": 0}
	case reflect.Chan, reflect.UnsafePointer:
		return pdMap{"k": "resource", "type": name}
	case reflect.Interface:
		if v.IsNil() {
			return pdMap{"k": "null"}
		}
		return pdNode(v.Elem(), d, seen)
	case reflect.Pointer:
		if v.IsNil() {
			return pdMap{"k": "null"}
		}
		p := v.Pointer()
		if seen[p] {
			return pdMap{"k": "recursion", "ref": "#" + strconv.FormatUint(uint64(p), 16)}
		}
		seen[p] = true
		defer delete(seen, p)
		return pdNode(v.Elem(), d, seen)
	}
	if d >= 6 {
		return pdMap{"k": "depth", "class": name}
	}
	switch v.Kind() {
	case reflect.Slice, reflect.Array:
		n := v.Len()
		items := []pdMap{}
		for i := 0; i < n && i < 200; i++ {
			items = append(items, pdMap{"key": i, "value": pdNode(v.Index(i), d+1, seen)})
		}
		return pdMap{"k": "array", "len": n, "list": true, "items": items, "truncated": n > 200}
	case reflect.Map:
		items := []pdMap{}
		it := v.MapRange()
		for it.Next() && len(items) < 200 {
			items = append(items, pdMap{"key": fmt.Sprint(it.Key()), "value": pdNode(it.Value(), d+1, seen)})
		}
		return pdMap{"k": "array", "len": v.Len(), "list": false, "items": items, "truncated": v.Len() > 200}
	case reflect.Struct:
		if !v.CanAddr() {
			c := reflect.New(v.Type()).Elem()
			c.Set(v)
			v = c
		}
		props := []pdMap{}
		for i := 0; i < v.NumField(); i++ {
			f := v.Field(i)
			vis := "public"
			if !v.Type().Field(i).IsExported() {
				vis = "private"
				// Show unexported fields too: this is a local debugger view.
				f = reflect.NewAt(f.Type(), unsafe.Pointer(f.UnsafeAddr())).Elem()
			}
			props = append(props, pdMap{"name": v.Type().Field(i).Name, "vis": vis, "value": pdNode(f, d+1, seen)})
		}
		return pdMap{"k": "object", "class": name, "id": "", "props": props}
	}
	return pdStr(fmt.Sprint(v), name)
}

func pdInt(i int64) pdMap {
	if i < 1<<53 && i > -(1<<53) {
		return pdMap{"k": "int", "v": i}
	}
	return pdMap{"k": "int", "v": 0, "s": strconv.FormatInt(i, 10)}
}

func pdStr(s, class string) pdMap {
	n := pdMap{"k": "string", "v": s, "len": len(s), "truncated": false}
	if len(s) > 20000 {
		n["v"], n["truncated"] = strings.ToValidUTF8(s[:20000], ""), true
	}
	if class != "" {
		n["class"] = class
	}
	return n
}

// dump prints any value as a structured node.
func dump(values ...any) {
	_, _, line, _ := runtime.Caller(1)
	for _, v := range values {
		pdEmit("dump", pdMap{"line": line, "value": pdNode(reflect.ValueOf(v), 0, map[uintptr]bool{})})
	}
}

func pdResult(line int, v any) {
	pdEmit("result", pdMap{"line": line, "value": pdNode(reflect.ValueOf(v), 0, map[uintptr]bool{})})
}

func pdBegin() {
	pdEmit("start", pdMap{"driver": os.Getenv("PADDOCK_TINKER_DRIVER"), "language": "go", "runtime": runtime.Version()})
}

func pdFinish() {
	ok := true
	if e := recover(); e != nil {
		ok = false
		line := 0
		for _, l := range strings.Split(string(debug.Stack()), "\n") {
			if i := strings.Index(l, "tinker:"); i >= 0 {
				fmt.Sscanf(l[i+7:], "%d", &line)
				break
			}
		}
		pdEmit("error", pdMap{"class": "panic", "message": fmt.Sprint(e), "file": "tinker", "line": line, "trace": []any{}})
	}
	var m runtime.MemStats
	runtime.ReadMemStats(&m)
	pdEmit("end", pdMap{"ms": float64(time.Since(pdStart).Microseconds()) / 1000, "memory_peak": m.Sys, "queries": 0, "ok": ok})
	os.Exit(0)
}
