// Package driver is an ATA batch driver: `ata-driver-batch/0` over NDJSON JSON-RPC 2.0 on
// stdin/stdout (docs/spec/tool-protocol.md §4.2–4.4). It knows the driver protocol and the
// observation records, not the program: `prepare` links it with the target package into one
// executable, each scenario's call goes to the target's Call function in this process, and
// the target's Python-convention replies become `result`, `args_after`, `stdout` and
// `x-kwargs-after` components in the shapes drivers/python-function/driver.py records.
// Standard library only.
package driver

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strconv"
	"strings"
)

const (
	protocol = "ata-driver-batch/0"
	name     = "go-dispatch"
	version  = "0.2.0"
	schema   = "urn:ata-protocol:schema:scenario:0"
)

var (
	components  = []string{"result", "args_after", "x-kwargs-after", "stdout"}
	bindingMaps = []string{"files", "lock_files", "artifacts"}
)

const (
	parseError     = -32700
	invalidRequest = -32600
	methodNotFound = -32601
	invalidParams  = -32602
	sessionState   = -32000
	infrastructure = -32001
)

type rpcError struct {
	code    int
	message string
}

func (e *rpcError) Error() string { return e.message }

func paramsError(format string, a ...any) error {
	return &rpcError{invalidParams, fmt.Sprintf(format, a...)}
}

type driver struct {
	call         func(request []byte) []byte // the linked target's Call
	target       *target                     // set by initialize
	observations []string                    // the declared `observations` slot
	finished     bool
}

// Serve runs one driver session on in and out and returns the process exit code. call is
// the target's Call function: it takes one call request (`{"fn", "args", "kwargs"}`) and
// returns one reply object. The target must not write to stdout, which carries the protocol.
func Serve(in io.Reader, out io.Writer, call func(request []byte) []byte) int {
	d := &driver{call: call}
	r, w := bufio.NewReader(in), bufio.NewWriter(out)
	for {
		line, err := r.ReadBytes('\n')
		if len(line) > 0 {
			if reply := d.handle(line); reply != nil {
				w.Write(append(reply, '\n'))
				if err := w.Flush(); err != nil {
					return 1
				}
			}
			if d.finished {
				return 0
			}
		}
		if err != nil {
			break
		}
	}
	fmt.Fprintln(os.Stderr, "go-dispatch driver: input ended without shutdown")
	return 1
}

// handle turns one request line into reply text, or nil for a notification.
func (d *driver) handle(line []byte) []byte {
	message, err := parseJSON(line)
	if err != nil {
		return errorText(nil, parseError, "parse error: "+err.Error())
	}
	if message.kind != jObj {
		return errorText(nil, invalidRequest, "a request is one JSON object")
	}
	id := message.member("id")
	if !echoable(id) {
		return errorText(nil, invalidRequest, "id must be a string, an integer within 2^53-1 or null")
	}
	jsonrpc, method := message.member("jsonrpc"), message.member("method")
	known := 0
	for _, k := range []string{"jsonrpc", "method", "params", "id"} {
		if message.member(k) != nil {
			known++
		}
	}
	if jsonrpc == nil || jsonrpc.kind != jStr || jsonrpc.s != "2.0" || method == nil || method.kind != jStr ||
		known != len(message.keys) {
		return errorText(id, invalidRequest, "not a JSON-RPC 2.0 request")
	}
	if id == nil {
		return nil
	}
	params := message.member("params")
	if params == nil {
		params = &node{kind: jObj}
	}
	var result []byte
	switch {
	case params.kind != jObj:
		err = paramsError("params must be an object")
	case method.s == "initialize":
		result, err = d.initialize(params)
	case method.s == "execute":
		result, err = d.execute(params)
	case method.s == "shutdown":
		result, err = d.shutdown(params)
	default:
		err = &rpcError{methodNotFound, "unknown method " + pyRepr(method.s)}
	}
	if err != nil {
		e := err.(*rpcError)
		return errorText(id, e.code, e.message)
	}
	b := append([]byte(`{"id":`), idText(id)...)
	b = append(b, `,"jsonrpc":"2.0","result":`...)
	b = append(b, result...)
	return append(b, '}')
}

func echoable(id *node) bool {
	switch {
	case id == nil || id.kind == jNull:
		return true
	case id.kind == jStr:
		return !id.lone
	case id.kind == jNum && isIntToken(id.s):
		v, err := strconv.ParseInt(id.s, 10, 64)
		return err == nil && v >= -safeInt && v <= safeInt
	}
	return false
}

func idText(id *node) []byte {
	switch {
	case id == nil || id.kind == jNull:
		return []byte("null")
	case id.kind == jStr:
		return appendString(nil, id.s)
	}
	return []byte(id.s)
}

func errorText(id *node, code int, message string) []byte {
	b := fmt.Appendf(nil, `{"error":{"code":%d,"message":`, code)
	b = appendString(b, message)
	b = append(b, `},"id":`...)
	b = append(b, idText(id)...)
	return append(b, `,"jsonrpc":"2.0"}`...)
}

func (d *driver) initialize(params *node) ([]byte, error) {
	if d.target != nil {
		return nil, &rpcError{sessionState, "already initialized"}
	}
	err := checkMembers(params, []string{"protocols", "side", "root", "slots", "bindings"}, "initialize", paramsError)
	if err != nil {
		return nil, err
	}
	protocols, side, root := params.member("protocols"), params.member("side"), params.member("root")
	slots, bindings := params.member("slots"), params.member("bindings")
	if protocols == nil || protocols.kind != jArr || !slices.ContainsFunc(protocols.items, func(n *node) bool {
		return n.kind == jStr && n.s == protocol
	}) {
		return nil, paramsError("protocols must include %s", protocol)
	}
	if side == nil || side.kind != jStr || side.s != "original" && side.s != "target" {
		return nil, paramsError("side must be original or target")
	}
	if root == nil || root.kind != jStr || !filepath.IsAbs(root.s) || !isDir(root.s) {
		return nil, paramsError("root must be an absolute directory")
	}
	if slots == nil || slots.kind != jObj {
		return nil, paramsError("slots must be an object")
	}
	if err := checkMembers(slots, []string{"observations"}, "slot", paramsError); err != nil {
		return nil, err
	}
	if err := checkBindings(bindings); err != nil {
		return nil, err
	}
	observations := []string{}
	if declared := slots.member("observations"); declared != nil {
		if declared.kind != jArr {
			return nil, paramsError("slot observations must be an array of distinct names")
		}
		var unsupported []string
		for _, n := range declared.items {
			if n.kind != jStr || slices.Contains(observations, n.s) {
				return nil, paramsError("slot observations must be an array of distinct names")
			}
			if !slices.Contains(components, n.s) {
				unsupported = append(unsupported, pyRepr(n.s))
			}
			observations = append(observations, n.s)
		}
		if len(unsupported) > 0 {
			return nil, paramsError("unsupported observations %s", strings.Join(unsupported, ", "))
		}
	}
	d.target, d.observations = &target{call: d.call}, observations
	b := append([]byte(`{"execution":"batch","name":`), appendString(nil, name)...)
	b = append(b, `,"observations":[`...)
	for i, o := range observations {
		if i > 0 {
			b = append(b, ',')
		}
		b = appendString(b, o)
	}
	b = append(b, `],"protocol":`...)
	b = appendString(b, protocol)
	b = append(b, `,"version":`...)
	b = appendString(b, version)
	return fmt.Appendf(b, `,"x-pid":%d}`, os.Getpid()), nil
}

func isDir(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.IsDir()
}

// checkBindings validates `bindings`. The driver reads none of them: the target is linked in.
func checkBindings(bindings *node) error {
	members := len(bindingMaps)
	if bindings != nil && bindings.kind == jObj && bindings.member("ignored_names") != nil {
		members++
	}
	if bindings == nil || bindings.kind != jObj || len(bindings.keys) != members {
		return paramsError("bindings must be {files, lock_files, artifacts}, with ignored_names where declared")
	}
	for _, what := range bindingMaps {
		if bindings.member(what) == nil {
			return paramsError("bindings must be {files, lock_files, artifacts}, with ignored_names where declared")
		}
	}
	for _, what := range bindingMaps {
		entries := bindings.member(what)
		if entries.kind != jObj {
			return paramsError("bindings.%s must be an object", what)
		}
		for i, key := range entries.keys {
			path := entries.items[i]
			if !namePattern.MatchString(key) || path.kind != jStr || !filepath.IsAbs(path.s) {
				return paramsError("bindings.%s maps binding names to absolute paths", what)
			}
		}
	}
	return nil
}

func (d *driver) execute(params *node) ([]byte, error) {
	if d.target == nil {
		return nil, &rpcError{sessionState, "not initialized"}
	}
	if err := checkMembers(params, []string{"scenarios"}, "execute", paramsError); err != nil {
		return nil, err
	}
	scenarios := params.member("scenarios")
	if scenarios == nil || scenarios.kind != jArr {
		return nil, paramsError("scenarios must be an array")
	}
	for _, item := range scenarios.items {
		if item.kind != jObj || len(item.keys) != 2 || item.member("scenario_id") == nil || item.member("body") == nil {
			return nil, paramsError("each scenario is exactly {scenario_id, body}")
		}
		if sid := item.member("scenario_id"); sid.kind != jStr || !digestPattern.MatchString(sid.s) {
			return nil, paramsError("scenario_id must be sha256: plus 64 lowercase hex digits")
		}
	}
	records, failures := []byte{}, []byte{}
	for _, item := range scenarios.items {
		sid := item.member("scenario_id").s
		out, err := d.run(sid, item.member("body"))
		if u, ok := err.(*unrunnable); ok {
			if len(failures) > 0 {
				failures = append(failures, ',')
			}
			failures = append(failures, `{"reason":`...)
			failures = appendString(failures, u.reason)
			failures = append(failures, `,"scenario_id":`...)
			failures = append(appendString(failures, sid), '}')
			continue
		}
		if err != nil {
			return nil, &rpcError{infrastructure, err.Error()}
		}
		for _, record := range out {
			if len(records) > 0 {
				records = append(records, ',')
			}
			records = append(records, record...)
		}
	}
	b := append([]byte(`{"failures":[`), failures...)
	b = append(b, `],"observations":[`...)
	b = append(b, records...)
	return append(b, "]}"...), nil
}

// run dispatches one scenario and returns its observation records in point order. An
// *unrunnable error is a scenario failure; any other error is call-wide.
func (d *driver) run(sid string, body *node) ([][]byte, error) {
	input, points, err := plan(body, d.observations)
	if err != nil {
		return nil, err
	}
	if err := checkValue(input); err != nil {
		return nil, failf("cannot decode input: %v", err)
	}
	c, err := callShape(input)
	if err != nil {
		return nil, err
	}
	r, err := d.target.invoke(targetRequest(c))
	if err != nil {
		return nil, err
	}
	if r.failure != nil {
		return nil, failf("%s", r.failure.s)
	}
	captured := map[string][]byte{}
	records := make([][]byte, 0, len(points))
	for _, pt := range points {
		names := slices.Clone(pt.components)
		sort.Strings(names) // RFC 8785 member order; component names are ASCII
		b := []byte(`{"observation":{`)
		for i, comp := range names {
			text, ok := captured[comp]
			if !ok {
				if text, err = r.component(comp); err != nil {
					return nil, err
				}
				captured[comp] = text
			}
			if i > 0 {
				b = append(b, ',')
			}
			b = append(appendString(b, comp), ':')
			b = append(b, text...)
		}
		b = append(b, `},"point":`...)
		b = appendString(b, pt.name)
		b = append(b, `,"scenario_id":`...)
		b = appendString(b, sid)
		b = append(b, `,"schema":`...)
		records = append(records, append(appendString(b, schema), '}'))
	}
	return records, nil
}

func (d *driver) shutdown(params *node) ([]byte, error) {
	if len(params.keys) > 0 {
		return nil, paramsError("shutdown takes {}")
	}
	d.finished = true
	return []byte("null"), nil
}
