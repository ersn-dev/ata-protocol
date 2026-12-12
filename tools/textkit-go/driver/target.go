package main

import (
	"bufio"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
)

// target is the session's target binary, speaking the dispatch protocol on its stdin/stdout.
type target struct {
	cmd    *exec.Cmd
	stdin  io.WriteCloser
	stdout *bufio.Reader
	broken error // set once the binary crashed or broke the protocol; every later call fails
}

func startTarget(path, root string) (*target, error) {
	cmd := exec.Command(path)
	cmd.Dir = root
	cmd.Stderr = os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		return nil, err
	}
	return &target{cmd: cmd, stdin: stdin, stdout: bufio.NewReader(stdout)}, nil
}

// call sends one request line and returns the decoded reply. Any error is call-wide.
func (p *target) call(request []byte) (*reply, error) {
	if p.broken != nil {
		return nil, p.broken
	}
	if _, err := p.stdin.Write(request); err != nil {
		return nil, p.fail("target binary refused the request: %v (%v)", err, p.exit())
	}
	line, err := p.stdout.ReadBytes('\n')
	if err != nil {
		return nil, p.fail("target binary ended without a reply: %v", p.exit())
	}
	n, err := parseJSON(line)
	if err != nil {
		return nil, p.fail("target binary sent invalid JSON: %v", err)
	}
	r, err := decodeReply(n)
	if err != nil {
		return nil, p.fail("target binary broke the dispatch protocol: %v", err)
	}
	return r, nil
}

func (p *target) fail(format string, a ...any) error {
	p.broken = fmt.Errorf(format, a...)
	return p.broken
}

// exit reaps a binary that stopped talking and describes how it ended.
func (p *target) exit() string {
	p.stdin.Close()
	if err := p.cmd.Wait(); err != nil {
		return err.Error()
	}
	return "exit status 0"
}

// close ends the session: EOF on the binary's stdin, then wait for a clean exit.
func (p *target) close() error {
	if p.broken != nil {
		return p.broken
	}
	p.broken = errors.New("target binary already closed")
	p.stdin.Close()
	if err := p.cmd.Wait(); err != nil {
		return fmt.Errorf("target binary did not exit cleanly: %v", err)
	}
	return nil
}

// reply is one decoded dispatch reply.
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
