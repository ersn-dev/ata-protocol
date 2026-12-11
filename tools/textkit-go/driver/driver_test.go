package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"strings"
	"testing"
)

const fakePortEnv = "GO_DISPATCH_FAKE_PORT"

func TestMain(m *testing.M) {
	if os.Getenv(fakePortEnv) == "1" {
		os.Exit(fakePort())
	}
	os.Exit(m.Run())
}

// fakePort is a tiny dispatch-protocol binary: the request's fn picks the reply.
func fakePort() int {
	in, out := bufio.NewReader(os.Stdin), bufio.NewWriter(os.Stdout)
	for {
		line, err := in.ReadBytes('\n')
		if err != nil {
			return 0
		}
		req, err := parseJSON(line)
		if err != nil {
			fmt.Fprintln(os.Stderr, "fake port:", err)
			return 2
		}
		args, kwargs := string(req.member("args").raw), string(req.member("kwargs").raw)
		var reply string
		switch fn := req.member("fn").s; fn {
		case "echo":
			reply = fmt.Sprintf(`{"ok":%s,"args_after":%s,"kwargs_after":%s,"stdout":""}`, args, args, kwargs)
		case "cwd":
			wd, _ := os.Getwd()
			reply = fmt.Sprintf(`{"ok":%s,"args_after":[],"kwargs_after":{"$map":[]},"stdout":""}`, appendString(nil, wd))
		case "print":
			reply = `{"ok":null,"args_after":[],"kwargs_after":{"$map":[]},"stdout":"h\u00e9llo\n"}`
		case "append":
			reply = `{"ok":null,"args_after":[["x"]],"kwargs_after":{"$map":[]},"stdout":""}`
		case "raise":
			reply = `{"error":{"label":"ValueError","native":"*errors.errorString","message":"bad\ud800"},` +
				`"args_after":[1],"kwargs_after":{"$map":[]},"stdout":"so far"}`
		case "float":
			reply = `{"ok":1.5,"args_after":[],"kwargs_after":{"$map":[]},"stdout":""}`
		case "crash":
			return 3
		case "garbage":
			reply = `{"ok":1}`
		default:
			reply = fmt.Sprintf(`{"failure":%s}`, appendString(nil, "unknown export "+pyRepr(fn)))
		}
		out.WriteString(reply + "\n")
		out.Flush()
	}
}

func sid(c byte) string { return "sha256:" + strings.Repeat(string(c), 64) }

func initLine(root, portPath, slots string) string {
	return fmt.Sprintf(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocols":["ata-driver/0"],`+
		`"side":"port","root":%s,"slots":%s,"bindings":{"files":{},"lock_files":{},"artifacts":{"port":%s}}}}`,
		appendString(nil, root), slots, appendString(nil, portPath))
}

const allObservations = `{"observations":["result","args_after","stdout","x-kwargs-after"]}`

// session starts a driver whose port binary is this test binary in fake-port mode.
func session(t *testing.T) (*driver, string) {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv(fakePortEnv, "1")
	root := t.TempDir()
	d := &driver{}
	got := decode(t, d.handle([]byte(initLine(root, exe, allObservations))))
	delete(got["result"].(map[string]any), "x-pid")
	assertEqual(t, got, `{"id":1,"jsonrpc":"2.0","result":{"execution":"batch","name":"go-dispatch",`+
		`"observations":["result","args_after","stdout","x-kwargs-after"],"protocol":"ata-driver/0","version":"0.1.0"}}`)
	t.Cleanup(func() { d.closePort() })
	return d, root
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
	d, root := session(t)
	got := execute(t, d,
		// ok: values, including the omitted-argument marker, pass through verbatim.
		body("echo", `[{"$string":"a"},{"$x-rust-anything-undefined":true}]`, `[["n",{"$int":"99999999999999999999"}]]`, all),
		body("print", `[]`, `[]`, `["stdout"]`),
		body("append", `[[]]`, `[]`, `["args_after","result"]`),
		body("raise", `[1]`, `[]`, all),
		body("cwd", `[]`, `[]`, `["result"]`),
	)
	assertEqual(t, got["result"], `{"failures":[],"observations":[`+
		record('0', `{"result":{"ok":[{"$string":"a"},{"$x-rust-anything-undefined":true}]},"args_after":[{"$string":"a"},{"$x-rust-anything-undefined":true}],`+
			`"stdout":{"$bytes":""},"x-kwargs-after":{"$map":[["n",{"$int":"99999999999999999999"}]]}}`)+","+
		record('1', `{"stdout":{"$bytes":"aMOpbGxvCg=="}}`)+","+
		record('2', `{"args_after":[["x"]],"result":{"ok":null}}`)+","+
		record('3', `{"result":{"error":{"kind":"x-python-56616c75654572726f72","native":"*errors.errorString",`+
			`"message":"bad\ufffd"}},"args_after":[1],"stdout":{"$bytes":"c28gZmFy"},"x-kwargs-after":{"$map":[]}}`)+","+
		record('4', fmt.Sprintf(`{"result":{"ok":%s}}`, appendString(nil, root)))+`]}`)
}

func TestExecuteFailures(t *testing.T) {
	d, _ := session(t)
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

func TestPortCrashAndProtocolViolationFailTheCall(t *testing.T) {
	for _, fn := range []string{"crash", "garbage"} {
		t.Run(fn, func(t *testing.T) {
			d, _ := session(t)
			got := execute(t, d, body("echo", `[]`, `[]`, `["result"]`), body(fn, `[]`, `[]`, `["result"]`))
			if _, ok := got["result"]; ok {
				t.Fatalf("a %s port produced a result: %v", fn, got)
			}
			if code := got["error"].(map[string]any)["code"]; code != float64(infrastructure) {
				t.Fatalf("code %v", code)
			}
			// The session stays failed rather than silently restarting the binary.
			again := execute(t, d, body("echo", `[]`, `[]`, `["result"]`))
			if _, ok := again["error"]; !ok {
				t.Fatalf("call after a %s port succeeded: %v", fn, again)
			}
		})
	}
}

func TestShutdown(t *testing.T) {
	d, _ := session(t)
	assertEqual(t, decode(t, d.handle([]byte(`{"jsonrpc":"2.0","id":7,"method":"shutdown","params":{}}`))),
		`{"id":7,"jsonrpc":"2.0","result":null}`)
	if !d.finished || d.exitCode != 0 {
		t.Fatalf("finished %v exit %d", d.finished, d.exitCode)
	}
	if d.port.cmd.ProcessState == nil || !d.port.cmd.ProcessState.Success() {
		t.Fatal("port binary was not reaped with a clean exit")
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
		{strings.Replace(initLine(root, "/bin/true", `{}`), `"ata-driver/0"`, `"other"`, 1), "-32602", "protocols must include ata-driver/0"},
		{initLine("relative", "/bin/true", `{}`), "-32602", "root must be an absolute directory"},
		{initLine(root, "/bin/true", `{"module":"m"}`), "-32602", "unknown slot member 'module'"},
		{initLine(root, "/bin/true", `{"observations":["result","result"]}`), "-32602", "slot observations must be an array of distinct names"},
		{initLine(root, "/bin/true", `{"observations":["result","x-heap"]}`), "-32602", "unsupported observations 'x-heap'"},
		{strings.Replace(initLine(root, "/bin/true", `{}`), `{"port":`, `{"other":`, 1), "-32602", "bindings.artifacts must name the port binary as port"},
		{initLine(root, "relative/port", `{}`), "-32602", "bindings.artifacts maps binding names to absolute paths"},
		{initLine(root, root+"/missing", `{}`), "-32001", ""},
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

func TestInitializeWithoutObservationsDeclaresNone(t *testing.T) {
	d := &driver{}
	t.Cleanup(func() { d.closePort() })
	got := decode(t, d.handle([]byte(initLine(t.TempDir(), "/bin/cat", `{}`))))
	if obs := got["result"].(map[string]any)["observations"]; !reflect.DeepEqual(obs, []any{}) {
		t.Fatalf("observations %v", obs)
	}
	reply := execute(t, d, body("echo", `[]`, `[]`, `["result"]`))
	assertEqual(t, reply["result"].(map[string]any)["failures"].([]any)[0].(map[string]any)["reason"],
		`"unsupported component 'result'"`)
}
