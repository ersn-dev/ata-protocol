package driver

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

// fakeCall is a tiny target Call: the request's fn picks the reply.
func fakeCall(request []byte) []byte {
	req, err := parseJSON(request)
	if err != nil {
		panic(err)
	}
	args, kwargs := string(req.member("args").raw), string(req.member("kwargs").raw)
	var reply string
	switch fn := req.member("fn").s; fn {
	case "echo":
		reply = fmt.Sprintf(`{"ok":%s,"args_after":%s,"kwargs_after":%s,"stdout":""}`, args, args, kwargs)
	case "print":
		reply = `{"ok":null,"args_after":[],"kwargs_after":{"$map":[]},"stdout":"h\u00e9llo\n"}`
	case "append":
		reply = `{"ok":null,"args_after":[["x"]],"kwargs_after":{"$map":[]},"stdout":""}`
	case "raise":
		reply = `{"error":{"native":"*errors.errorString","message":"bad\ud800"},` +
			`"args_after":[1],"kwargs_after":{"$map":[]},"stdout":"so far"}`
	case "trap":
		reply = `{"error":{"kind":"x-trap","native":"RuntimeTrap"},` +
			`"args_after":[],"kwargs_after":{"$map":[]},"stdout":""}`
	case "float":
		reply = `{"ok":1.5,"args_after":[],"kwargs_after":{"$map":[]},"stdout":""}`
	case "crash":
		panic("target crashed")
	case "garbage":
		reply = `{"ok":1}`
	default:
		reply = fmt.Sprintf(`{"failure":%s}`, appendString(nil, "unknown export "+pyRepr(fn)))
	}
	return []byte(reply)
}

func sid(c byte) string { return "sha256:" + strings.Repeat(string(c), 64) }

func initLine(root, artifactPath, slots string) string {
	return fmt.Sprintf(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocols":["ata-driver-batch/0"],`+
		`"side":"target","root":%s,"slots":%s,"bindings":{"files":{},"lock_files":{},"artifacts":{"driver":%s}}}}`,
		appendString(nil, root), slots, appendString(nil, artifactPath))
}

const allObservations = `{"observations":["result","args_after","stdout","x-kwargs-after"]}`

// session starts an initialized driver linked with fakeCall.
func session(t *testing.T) *driver {
	t.Helper()
	root := t.TempDir()
	d := &driver{call: fakeCall}
	got := decode(t, d.handle([]byte(initLine(root, filepath.Join(root, "driver"), allObservations))))
	delete(got["result"].(map[string]any), "x-pid")
	assertEqual(t, got, `{"id":1,"jsonrpc":"2.0","result":{"execution":"batch","name":"go-dispatch",`+
		`"observations":["result","args_after","stdout","x-kwargs-after"],"protocol":"ata-driver-batch/0","version":"0.2.0"}}`)
	return d
}

func decode(t *testing.T, text []byte) map[string]any {
	t.Helper()
	var v map[string]any
	if err := json.Unmarshal(text, &v); err != nil {
		t.Fatalf("reply %s: %v", text, err)
	}
	return v
}

func assertEqual(t *testing.T, got any, want string) {
	t.Helper()
	var w any
	if err := json.Unmarshal([]byte(want), &w); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(got, w) {
		g, _ := json.Marshal(got)
		t.Fatalf("got  %s\nwant %s", g, want)
	}
}

func body(fn, args, kwargs, components string) string {
	return fmt.Sprintf(`{"steps":[{"action":"call","input":{"$map":[["fn",%q],["args",%s],["kwargs",{"$map":%s}]]}}],`+
		`"points":{"after-call":{"after_step":0,"components":%s}}}`, fn, args, kwargs, components)
}

func execute(t *testing.T, d *driver, scenarios ...string) map[string]any {
	t.Helper()
	items := make([]string, len(scenarios))
	for i, s := range scenarios {
		items[i] = fmt.Sprintf(`{"scenario_id":%q,"body":%s}`, sid("0123456789abcdef"[i]), s)
	}
	line := `{"jsonrpc":"2.0","id":"x","method":"execute","params":{"scenarios":[` + strings.Join(items, ",") + `]}}`
	return decode(t, d.handle([]byte(line)))
}

func record(scenario byte, observation string) string {
	return fmt.Sprintf(`{"observation":%s,"point":"after-call","scenario_id":%q,"schema":"urn:ata-protocol:schema:scenario:0"}`,
		observation, sid(scenario))
}

const all = `["result","args_after","stdout","x-kwargs-after"]`

func TestExecuteObservations(t *testing.T) {
	d := session(t)
	got := execute(t, d,
		// ok: values, including the omitted-argument marker, pass through verbatim.
		body("echo", `[{"$string":"a"},{"$x-rust-anything-undefined":true}]`, `[["n",{"$int":"99999999999999999999"}]]`, all),
		body("print", `[]`, `[]`, `["stdout"]`),
		body("append", `[[]]`, `[]`, `["args_after","result"]`),
		body("raise", `[1]`, `[]`, all),
		body("trap", `[]`, `[]`, `["result"]`),
	)
	assertEqual(t, got["result"], `{"failures":[],"observations":[`+
		record('0', `{"result":{"ok":[{"$string":"a"},{"$x-rust-anything-undefined":true}]},"args_after":[{"$string":"a"},{"$x-rust-anything-undefined":true}],`+
			`"stdout":{"$bytes":""},"x-kwargs-after":{"$map":[["n",{"$int":"99999999999999999999"}]]}}`)+","+
		record('1', `{"stdout":{"$bytes":"aMOpbGxvCg=="}}`)+","+
		record('2', `{"args_after":[["x"]],"result":{"ok":null}}`)+","+
		record('3', `{"result":{"error":{"kind":"error","native":"*errors.errorString",`+
			`"message":"bad\ufffd"}},"args_after":[1],"stdout":{"$bytes":"c28gZmFy"},"x-kwargs-after":{"$map":[]}}`)+","+
		record('4', `{"result":{"error":{"kind":"x-trap","native":"RuntimeTrap"}}}`)+`]}`)
}

func TestExecuteFailures(t *testing.T) {
	d := session(t)
	twoSteps := `{"steps":[{"action":"call","input":null},{"action":"call","input":null}],` +
		`"points":{"p":{"after_step":0,"components":["result"]}}}`
	afterOne := strings.Replace(body("echo", `[]`, `[]`, `["result"]`), `"after_step":0`, `"after_step":1`, 1)
	noFn := `{"steps":[{"action":"call","input":{"$map":[["args",[]]]}}],"points":{"p":{"after_step":0,"components":["result"]}}}`
	got := execute(t, d,
		body("nope", `[]`, `[]`, `["result"]`),
		twoSteps,
		afterOne,
		body("echo", `[]`, `[]`, `["x-other"]`),
		noFn,
		body("echo", `[1.5]`, `[]`, `["result"]`),
		body("float", `[]`, `[]`, `["args_after"]`),
		body("float", `[]`, `[]`, `["result"]`),
	)
	assertEqual(t, got["result"], `{"observations":[`+record('6', `{"args_after":[]}`)+`],"failures":[`+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"unknown export 'nope'"},`, sid('0'))+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"this driver runs exactly one step"},`, sid('1'))+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"point 'after-call': after_step must be 0"},`, sid('2'))+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"unsupported component 'x-other'"},`, sid('3'))+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"fn must be a string"},`, sid('4'))+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"cannot decode input: a JSON number with fraction, exponent or -0 is not a value; use $float"},`, sid('5'))+
		fmt.Sprintf(`{"scenario_id":%q,"reason":"result not representable: a JSON number with fraction, exponent or -0 is not a value; use $float"}`, sid('7'))+
		`]}`)
}

func TestTargetCrashAndProtocolViolationFailTheCall(t *testing.T) {
	for _, fn := range []string{"crash", "garbage"} {
		t.Run(fn, func(t *testing.T) {
			d := session(t)
			got := execute(t, d, body("echo", `[]`, `[]`, `["result"]`), body(fn, `[]`, `[]`, `["result"]`))
			if _, ok := got["result"]; ok {
				t.Fatalf("a %s target produced a result: %v", fn, got)
			}
			if code := got["error"].(map[string]any)["code"]; code != float64(infrastructure) {
				t.Fatalf("code %v", code)
			}
			// The session stays failed rather than calling into a broken target again.
			again := execute(t, d, body("echo", `[]`, `[]`, `["result"]`))
			if _, ok := again["error"]; !ok {
				t.Fatalf("call after a %s target succeeded: %v", fn, again)
			}
		})
	}
}

func TestShutdown(t *testing.T) {
	d := session(t)
	assertEqual(t, decode(t, d.handle([]byte(`{"jsonrpc":"2.0","id":7,"method":"shutdown","params":{}}`))),
		`{"id":7,"jsonrpc":"2.0","result":null}`)
	if !d.finished {
		t.Fatal("shutdown did not finish the session")
	}
}

func TestServeExitsCleanlyOnlyAfterShutdown(t *testing.T) {
	root := t.TempDir()
	init := initLine(root, filepath.Join(root, "driver"), allObservations) + "\n"
	var out strings.Builder
	shutdown := `{"jsonrpc":"2.0","id":2,"method":"shutdown","params":{}}` + "\n"
	if code := Serve(strings.NewReader(init+shutdown), &out, fakeCall); code != 0 {
		t.Fatalf("exit %d after shutdown: %s", code, out.String())
	}
	if lines := strings.Count(out.String(), "\n"); lines != 2 {
		t.Fatalf("%d reply lines: %s", lines, out.String())
	}
	if code := Serve(strings.NewReader(init), &strings.Builder{}, fakeCall); code != 1 {
		t.Fatalf("exit %d without shutdown", code)
	}
}

func TestRequestErrors(t *testing.T) {
	root := t.TempDir()
	cases := []struct{ line, code, message string }{
		{`{"a":1,"a":2}`, "-32700", ""},
		{`[]`, "-32600", "a request is one JSON object"},
		{`{"jsonrpc":"2.0","id":1.0,"method":"x"}`, "-32600", "id must be a string, an integer within 2^53-1 or null"},
		{`{"jsonrpc":"2.0","id":1,"method":"x","extra":0}`, "-32600", "not a JSON-RPC 2.0 request"},
		{`{"jsonrpc":"2.0","id":1,"method":"x"}`, "-32601", "unknown method 'x'"},
		{`{"jsonrpc":"2.0","id":1,"method":"execute","params":[]}`, "-32602", "params must be an object"},
		{`{"jsonrpc":"2.0","id":1,"method":"execute","params":{"scenarios":[]}}`, "-32000", "not initialized"},
		{`{"jsonrpc":"2.0","id":1,"method":"shutdown","params":{"x":1}}`, "-32602", "shutdown takes {}"},
		{strings.Replace(initLine(root, root+"/driver", `{}`), `"ata-driver-batch/0"`, `"other"`, 1), "-32602", "protocols must include ata-driver-batch/0"},
		{initLine("relative", root+"/driver", `{}`), "-32602", "root must be an absolute directory"},
		{initLine(root, root+"/driver", `{"module":"m"}`), "-32602", "unknown slot member 'module'"},
		{initLine(root, root+"/driver", `{"observations":["result","result"]}`), "-32602", "slot observations must be an array of distinct names"},
		{initLine(root, root+"/driver", `{"observations":["result","x-heap"]}`), "-32602", "unsupported observations 'x-heap'"},
		{initLine(root, "relative/driver", `{}`), "-32602", "bindings.artifacts maps binding names to absolute paths"},
		{strings.Replace(initLine(root, root+"/driver", `{}`), `"lock_files":{}`, `"lock_files":{},"shared_files":{}`, 1), "-32602", "bindings must be {files, lock_files, artifacts}, with ignored_names where declared"},
	}
	for _, c := range cases {
		got := decode(t, (&driver{}).handle([]byte(c.line)))
		e := got["error"].(map[string]any)
		if fmt.Sprint(e["code"]) != c.code || c.message != "" && e["message"] != c.message {
			t.Errorf("%s\n  got %v", c.line, e)
		}
	}
	if reply := (&driver{}).handle([]byte(`{"jsonrpc":"2.0","method":"shutdown"}`)); reply != nil {
		t.Errorf("notification answered: %s", reply)
	}
}

func TestInitializeAcceptsIgnoredNames(t *testing.T) {
	root := t.TempDir()
	line := strings.Replace(initLine(root, root+"/driver", `{}`), `"lock_files":{}`, `"lock_files":{},"ignored_names":["cache"]`, 1)
	if got := decode(t, (&driver{call: fakeCall}).handle([]byte(line))); got["error"] != nil {
		t.Errorf("refused: %v", got["error"])
	}
}

func TestInitializeWithoutObservationsDeclaresNone(t *testing.T) {
	d := &driver{call: fakeCall}
	root := t.TempDir()
	got := decode(t, d.handle([]byte(initLine(root, filepath.Join(root, "driver"), `{}`))))
	if obs := got["result"].(map[string]any)["observations"]; !reflect.DeepEqual(obs, []any{}) {
		t.Fatalf("observations %v", obs)
	}
	reply := execute(t, d, body("echo", `[]`, `[]`, `["result"]`))
	assertEqual(t, reply["result"].(map[string]any)["failures"].([]any)[0].(map[string]any)["reason"],
		`"unsupported component 'result'"`)
}

func TestDecodeReplyErrorShape(t *testing.T) {
	wrap := func(errJSON string) []byte {
		return []byte(fmt.Sprintf(`{"error":%s,"args_after":[],"kwargs_after":{"$map":[]},"stdout":""}`, errJSON))
	}
	valid := []struct {
		errJSON string
		want    string
	}{
		{
			`{"native":"ValueError"}`,
			`{"error":{"kind":"error","native":"ValueError"}}`,
		},
		{
			`{"native":"ValueError","message":"bad\ud800"}`,
			`{"error":{"kind":"error","message":"bad` + "\ufffd" + `","native":"ValueError"}}`,
		},
		{
			`{"kind":"error","native":"ValueError","message":"bad"}`,
			`{"error":{"kind":"error","message":"bad","native":"ValueError"}}`,
		},
		{
			`{"kind":"x-trap.v1_a","native":"RuntimeTrap"}`,
			`{"error":{"kind":"x-trap.v1_a","native":"RuntimeTrap"}}`,
		},
	}
	for _, c := range valid {
		n, err := parseJSON(wrap(c.errJSON))
		if err != nil {
			t.Fatalf("%s: %v", c.errJSON, err)
		}
		r, err := decodeReply(n)
		if err != nil {
			t.Fatalf("%s: unexpected error: %v", c.errJSON, err)
		}
		got, err := r.component("result")
		if err != nil {
			t.Fatalf("%s: component error: %v", c.errJSON, err)
		}
		if string(got) != c.want {
			t.Errorf("%s\n got %s\nwant %s", c.errJSON, got, c.want)
		}
	}

	invalid := []string{
		`"oops"`,
		`{}`,
		`{"message":"bad"}`,
		`{"native":123}`,
		`{"native":"bad\ud800"}`,
		`{"native":"ValueError","message":123}`,
		`{"native":"ValueError","label":"ValueError"}`,
		`{"native":"ValueError","extra":true}`,
		`{"kind":1,"native":"ValueError"}`,
		`{"kind":"ValueError","native":"ValueError"}`,
		`{"kind":"x-Bad","native":"ValueError"}`,
		`{"kind":"x-","native":"ValueError"}`,
		`{"kind":"x-a\ud800","native":"ValueError"}`,
	}
	for _, errJSON := range invalid {
		n, err := parseJSON(wrap(errJSON))
		if err != nil {
			t.Fatalf("%s: %v", errJSON, err)
		}
		if _, err := decodeReply(n); err == nil {
			t.Errorf("accepted invalid error payload: %s", errJSON)
		}
	}
}

func TestConformanceInvalidCalls(t *testing.T) {
	raw, err := os.ReadFile("../../../conformance/function-call/cases.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases struct {
		Calls []struct {
			Name  string          `json:"name"`
			Valid bool            `json:"valid"`
			Body  json.RawMessage `json:"body"`
		} `json:"calls"`
	}
	if err := json.Unmarshal(raw, &cases); err != nil {
		t.Fatal(err)
	}
	d := session(t)
	checked := 0
	for _, c := range cases.Calls {
		if c.Valid {
			continue
		}
		checked++
		t.Run(c.Name, func(t *testing.T) {
			got := execute(t, d, string(c.Body))
			if rpcErr, hasErr := got["error"]; hasErr {
				t.Fatalf("unexpected RPC error: %v", rpcErr)
			}
			res := got["result"].(map[string]any)
			if obs := res["observations"].([]any); len(obs) != 0 {
				t.Fatalf("expected no observations, got %v", obs)
			}
			failures := res["failures"].([]any)
			if len(failures) != 1 {
				t.Fatalf("expected 1 failure, got %v", failures)
			}
			f := failures[0].(map[string]any)
			if f["scenario_id"] != sid('0') {
				t.Fatalf("scenario_id %v, want %q", f["scenario_id"], sid('0'))
			}
			if reason, ok := f["reason"].(string); !ok || reason == "" {
				t.Fatalf("expected non-empty failure reason, got %v", f["reason"])
			}
		})
	}
	if checked == 0 {
		t.Fatal("no invalid calls found in conformance/function-call/cases.json")
	}
}
