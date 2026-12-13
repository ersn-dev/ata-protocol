// Command go-dispatch is an ATA batch driver: `ata-driver-batch/0` over NDJSON JSON-RPC 2.0 on
// stdin/stdout (docs/spec/tool-protocol.md §4.2–4.4). It knows the driver protocol and the
// observation records, not the program: each scenario's call goes to a target binary (the
// `target` input artifact) over the line-delimited dispatch protocol, and the binary's
// Python-convention replies become `result`, `args_after`, `stdout` and `x-kwargs-after`
// components in the shapes drivers/python-function/driver.py records. Standard library only.
package main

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
	version  = "0.1.0"
	schema   = "urn:ata-protocol:schema:scenario:0"
	// attemptLogEnv names the host-owned attempt log (drivers/python-function README).
	attemptLogEnv = "ATA_X_ATTEMPT_LOG"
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
	target       *target
	observations []string // the declared `observations` slot
	finished     bool
	exitCode     int
}

func main() {
	os.Exit(serve(os.Stdin, os.Stdout))
}

func serve(in io.Reader, out io.Writer) int {
	d := &driver{}
	r, w := bufio.NewReader(in), bufio.NewWriter(out)
	for {
		line, err := r.ReadBytes('\n')
		if len(line) > 0 {
			if reply := d.handle(line); reply != nil {
				w.Write(append(reply, '\n'))
				if err := w.Flush(); err != nil {
					d.closeTarget()
					return 1
				}
			}
			if d.finished {
				return d.exitCode
			}
		}
		if err != nil {
			break
		}
	}
	fmt.Fprintln(os.Stderr, "go-dispatch driver: input ended without shutdown")
	d.closeTarget()
	return 1
}

func (d *driver) closeTarget() error {
	if d.target == nil {
		return nil
	}
	return d.target.close()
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
	artifacts, err := checkBindings(bindings)
	if err != nil {
		return nil, err
	}
	binary := artifacts.member("target")
	if binary == nil {
		return nil, paramsError("bindings.artifacts must name the target binary as target")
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
	p, err := startTarget(binary.s, root.s)
	if err != nil {
		return nil, &rpcError{infrastructure, "cannot start the target binary: " + err.Error()}
	}
	d.target, d.observations = p, observations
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

// checkBindings validates `bindings` and returns its `artifacts` map.
func checkBindings(bindings *node) (*node, error) {
	if bindings == nil || bindings.kind != jObj || len(bindings.keys) != len(bindingMaps) {
		return nil, paramsError("bindings must be exactly {files, lock_files, artifacts}")
	}
	for _, what := range bindingMaps {
		if bindings.member(what) == nil {
			return nil, paramsError("bindings must be exactly {files, lock_files, artifacts}")
		}
	}
	for _, what := range bindingMaps {
		entries := bindings.member(what)
		if entries.kind != jObj {
			return nil, paramsError("bindings.%s must be an object", what)
		}
		for i, key := range entries.keys {
			path := entries.items[i]
			if !namePattern.MatchString(key) || path.kind != jStr || !filepath.IsAbs(path.s) {
				return nil, paramsError("bindings.%s maps binding names to absolute paths", what)
			}
		}
	}
	return bindings.member("artifacts"), nil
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
		if err := recordAttempt(sid); err != nil {
			return nil, &rpcError{infrastructure, "attempt log: " + err.Error()}
		}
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

// recordAttempt appends one attempt record before running a scenario, if the host asked.
func recordAttempt(sid string) error {
	path, ok := os.LookupEnv(attemptLogEnv)
	if !ok {
		return nil
	}
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_APPEND, 0)
	if err != nil {
		return err
	}
	line := fmt.Appendf(nil, `{"pid":%d,"scenario_id":`, os.Getpid())
	line = append(appendString(line, sid), "}\n"...)
	_, err = f.Write(line)
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	return err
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
	r, err := d.target.call(targetRequest(c))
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
	if err := d.closeTarget(); err != nil {
		d.exitCode = 1
		return nil, &rpcError{infrastructure, err.Error()}
	}
	return []byte("null"), nil
}
