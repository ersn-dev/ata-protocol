package driver

import (
	"fmt"
	"regexp"
	"slices"
	"strconv"
)

var (
	namePattern      = regexp.MustCompile(`^[a-z0-9][a-z0-9._-]*$`)
	extensionPattern = regexp.MustCompile(`^x-[a-z0-9][a-z0-9._-]*$`)
	digestPattern    = regexp.MustCompile(`^sha256:[0-9a-f]{64}$`)
)

// unrunnable means the driver cannot run one scenario at all: a `failures` entry.
type unrunnable struct{ reason string }

func (u *unrunnable) Error() string { return u.reason }

func failf(format string, a ...any) error {
	return &unrunnable{fmt.Sprintf(format, a...)}
}

// checkMembers allows the listed members and plain-JSON `x-` extension members of obj.
func checkMembers(obj *node, allowed []string, what string, fail func(string, ...any) error) error {
	for i, key := range obj.keys {
		if slices.Contains(allowed, key) {
			continue
		}
		if !extensionPattern.MatchString(key) {
			return fail("unknown %s member %s", what, pyRepr(key))
		}
		if err := checkPlain(obj.items[i]); err != nil {
			return fail("invalid %s member %s: %v", what, pyRepr(key), err)
		}
	}
	return nil
}

type point struct {
	name       string
	components []string
}

// plan validates a body against what this driver runs: one `call` step and points after
// step 0 whose components the session declared. It returns the step input and the points.
func plan(body *node, declared []string) (*node, []point, error) {
	if body.kind != jObj {
		return nil, nil, failf("body is not an object")
	}
	if err := checkMembers(body, []string{"steps", "points"}, "body", failf); err != nil {
		return nil, nil, err
	}
	steps, points := body.member("steps"), body.member("points")
	if steps == nil || steps.kind != jArr || len(steps.items) != 1 {
		return nil, nil, failf("this driver runs exactly one step")
	}
	step := steps.items[0]
	if step.kind != jObj {
		return nil, nil, failf("step is not an object")
	}
	if err := checkMembers(step, []string{"action", "input"}, "step", failf); err != nil {
		return nil, nil, err
	}
	if action := step.member("action"); action == nil || action.kind != jStr || action.s != "call" {
		return nil, nil, failf("unknown action %s", nodeRepr(action))
	}
	input := step.member("input")
	if input == nil {
		return nil, nil, failf("call step without input")
	}
	if points == nil || points.kind != jObj || len(points.keys) == 0 {
		return nil, nil, failf("points must be a non-empty object")
	}
	out := make([]point, 0, len(points.keys))
	for i, name := range points.keys {
		decl := points.items[i]
		if !namePattern.MatchString(name) {
			return nil, nil, failf("invalid point name %s", pyRepr(name))
		}
		if decl.kind != jObj {
			return nil, nil, failf("point %s is not an object", pyRepr(name))
		}
		if err := checkMembers(decl, []string{"after_step", "components"}, "point", failf); err != nil {
			return nil, nil, err
		}
		if after := decl.member("after_step"); after == nil || !isZero(after) {
			return nil, nil, failf("point %s: after_step must be 0", pyRepr(name))
		}
		components := decl.member("components")
		if components == nil || components.kind != jArr || len(components.items) == 0 {
			return nil, nil, failf("point %s: components must be a non-empty array", pyRepr(name))
		}
		names := make([]string, 0, len(components.items))
		for _, c := range components.items {
			if c.kind == jStr && slices.Contains(names, c.s) {
				return nil, nil, failf("point %s: repeated component", pyRepr(name))
			}
			if c.kind != jStr || !slices.Contains(declared, c.s) {
				return nil, nil, failf("unsupported component %s", nodeRepr(c))
			}
			names = append(names, c.s)
		}
		out = append(out, point{name, names})
	}
	return input, out, nil
}

// isZero mirrors Python's `after == 0` for a non-bool JSON value: 0, -0, 0.0, 1e-400 ...
func isZero(n *node) bool {
	if n.kind != jNum {
		return false
	}
	f, _ := strconv.ParseFloat(n.s, 64)
	return f == 0
}

// call is a decoded call input: the function name and the verbatim ADR-015 argument values.
type call struct {
	fn     string
	args   []*node
	kwargs []*node // [key, value] entry pairs
}

// callShape decodes a validated input value: a map of `fn`, `args` and optional `kwargs`.
func callShape(input *node) (call, error) {
	entries, ok := mapEntries(input)
	if !ok {
		return call{}, failf("call input must be a map of fn, args and optional kwargs")
	}
	parts := map[string]*node{}
	for _, entry := range entries {
		key, ok := stringValue(entry.items[0])
		if !ok || (key != "fn" && key != "args" && key != "kwargs") {
			return call{}, failf("call input must be a map of fn, args and optional kwargs")
		}
		parts[key] = entry.items[1]
	}
	var c call
	if fn := parts["fn"]; fn == nil {
		return call{}, failf("fn must be a string")
	} else if c.fn, ok = stringValue(fn); !ok {
		return call{}, failf("fn must be a string")
	}
	if args := parts["args"]; args == nil {
		return call{}, failf("args must be a list")
	} else if c.args, ok = listItems(args); !ok {
		return call{}, failf("args must be a list")
	}
	if kwargs := parts["kwargs"]; kwargs != nil {
		c.kwargs, ok = mapEntries(kwargs)
		for _, entry := range c.kwargs {
			if _, isText := stringValue(entry.items[0]); !isText {
				ok = false
			}
		}
		if !ok {
			return call{}, failf("kwargs must be a map with string keys")
		}
	}
	return c, nil
}

// stringValue, listItems and mapEntries read a validated value of that core type.
func stringValue(n *node) (string, bool) {
	if n.kind == jStr {
		return n.s, true
	}
	if p := n.member("$string"); n.kind == jObj && p != nil {
		return p.s, true
	}
	return "", false
}

func listItems(n *node) ([]*node, bool) {
	if n.kind == jArr {
		return n.items, true
	}
	if p := n.member("$list"); n.kind == jObj && p != nil {
		return p.items, true
	}
	return nil, false
}

func mapEntries(n *node) ([]*node, bool) {
	if p := n.member("$map"); n.kind == jObj && p != nil {
		return p.items, true
	}
	return nil, false
}

// targetRequest is the call request for c: `{"fn", "args", "kwargs"}` with verbatim values.
func targetRequest(c call) []byte {
	b := append([]byte(`{"fn":`), appendString(nil, c.fn)...)
	b = append(b, `,"args":[`...)
	for i, a := range c.args {
		if i > 0 {
			b = append(b, ',')
		}
		b = append(b, a.raw...)
	}
	b = append(b, `],"kwargs":{"$map":[`...)
	for i, entry := range c.kwargs {
		if i > 0 {
			b = append(b, ',')
		}
		b = append(b, '[')
		b = append(b, entry.items[0].raw...)
		b = append(b, ',')
		b = append(b, entry.items[1].raw...)
		b = append(b, ']')
	}
	return append(b, "]}}"...)
}
