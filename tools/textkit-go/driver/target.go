package driver

import (
	"encoding/base64"
	"errors"
	"fmt"
)

// target is the session's linked target: its Call function, run in this process.
type target struct {
	call   func(request []byte) []byte
	broken error // set once the target panicked or broke the call interface; every later call fails
}

// invoke sends one request and returns the decoded reply. Any error is call-wide.
func (p *target) invoke(request []byte) (r *reply, err error) {
	if p.broken != nil {
		return nil, p.broken
	}
	defer func() {
		if v := recover(); v != nil {
			r, err = nil, p.fail("target panicked: %v", v)
		}
	}()
	n, err := parseJSON(p.call(request))
	if err != nil {
		return nil, p.fail("target sent invalid JSON: %v", err)
	}
	if r, err = decodeReply(n); err != nil {
		return nil, p.fail("target broke the call interface: %v", err)
	}
	return r, nil
}

func (p *target) fail(format string, a ...any) error {
	p.broken = fmt.Errorf(format, a...)
	return p.broken
}

// reply is one decoded call reply.
type reply struct {
	failure     *node // set for {"failure": ...}; nothing else is
	ok          *node // one of ok and errorObj
	errorObj    *node
	argsAfter   *node
	kwargsAfter *node
	stdout      *node
}

// decodeReply checks the reply shape. Values inside are checked only when a point asks for
// them, as driver.py captures components lazily.
func decodeReply(n *node) (*reply, error) {
	if n.kind != jObj {
		return nil, errors.New("a reply is one JSON object")
	}
	r := &reply{failure: n.member("failure")}
	if r.failure != nil {
		if len(n.keys) != 1 || r.failure.kind != jStr {
			return nil, errors.New(`a failure reply is exactly {"failure": text}`)
		}
		return r, nil
	}
	r.ok, r.errorObj = n.member("ok"), n.member("error")
	r.argsAfter, r.kwargsAfter, r.stdout = n.member("args_after"), n.member("kwargs_after"), n.member("stdout")
	if (r.ok == nil) == (r.errorObj == nil) || len(n.keys) != 4 ||
		r.argsAfter == nil || r.kwargsAfter == nil || r.stdout == nil {
		return nil, errors.New("a reply holds ok or error, args_after, kwargs_after and stdout")
	}
	if r.argsAfter.kind != jArr {
		return nil, errors.New("args_after must be an array")
	}
	if _, isMap := mapEntries(r.kwargsAfter); !isMap {
		return nil, errors.New("kwargs_after must be a $map")
	}
	if r.stdout.kind != jStr {
		return nil, errors.New("stdout must be a string")
	}
	if e := r.errorObj; e != nil {
		kind, native, message := e.member("kind"), e.member("native"), e.member("message")
		want := 1
		if kind != nil {
			want++
		}
		if message != nil {
			want++
		}
		if e.kind != jObj || len(e.keys) != want ||
			native == nil || native.kind != jStr || native.lone ||
			message != nil && message.kind != jStr ||
			kind != nil && (kind.kind != jStr || kind.lone || kind.s != "error" && !extensionPattern.MatchString(kind.s)) {
			return nil, errors.New("error must be {native, optional message, optional kind}")
		}
	}
	return r, nil
}

// component returns the observation component name of r as JSON text.
func (r *reply) component(name string) ([]byte, error) {
	switch name {
	case "result":
		if r.ok != nil {
			if err := checkValue(r.ok); err != nil {
				return nil, failf("result not representable: %v", err)
			}
			return append(append([]byte(`{"ok":`), r.ok.raw...), '}'), nil
		}
		kind := "error"
		if k := r.errorObj.member("kind"); k != nil {
			kind = k.s
		}
		b := append([]byte(`{"error":{"kind":`), appendString(nil, kind)...)
		if message := r.errorObj.member("message"); message != nil {
			b = append(append(b, `,"message":`...), appendString(nil, message.s)...)
		}
		b = append(append(b, `,"native":`...), appendString(nil, r.errorObj.member("native").s)...)
		return append(b, "}}"...), nil
	case "args_after", "x-kwargs-after":
		v := r.argsAfter
		if name == "x-kwargs-after" {
			v = r.kwargsAfter
		}
		if err := checkValue(v); err != nil {
			return nil, failf("%s not representable: %v", name, err)
		}
		return v.raw, nil
	case "stdout":
		if r.stdout.lone {
			return nil, failf("stdout not representable: %v", errLone)
		}
		b := append([]byte(`{"$bytes":"`), base64.StdEncoding.EncodeToString([]byte(r.stdout.s))...)
		return append(b, `"}`...), nil
	}
	panic("component outside the supported set: " + name)
}
