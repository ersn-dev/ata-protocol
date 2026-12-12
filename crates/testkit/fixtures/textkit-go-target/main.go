package main

import (
	"bufio"
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
)

func main() {
	in := bufio.NewReader(os.Stdin)
	out := bufio.NewWriter(os.Stdout)
	for {
		line, err := in.ReadBytes('\n')
		if len(bytes.TrimSpace(line)) > 0 {
			out.WriteString(handle(line))
			out.WriteByte('\n')
			if ferr := out.Flush(); ferr != nil {
				fmt.Fprintln(os.Stderr, "textkit-target:", ferr)
				os.Exit(1)
			}
		}
		if errors.Is(err, io.EOF) {
			return
		}
		if err != nil {
			fmt.Fprintln(os.Stderr, "textkit-target:", err)
			os.Exit(1)
		}
	}
}

func failure(format string, args ...any) string {
	return jsonText(obj("failure", fmt.Sprintf(format, args...)))
}

// handle answers one dispatch request line.
func handle(line []byte) string {
	reply, _ := eval(line)
	return reply
}

// eval answers one dispatch request line and returns any raised *pyErr.
func eval(line []byte) (string, *pyErr) {
	v, err := parseJSON(line)
	if err != nil {
		return failure("cannot decode input: %v", err), nil
	}
	req, ok := v.(*jsonObj)
	if !ok {
		return failure("a request is one JSON object"), nil
	}
	fnv, _ := req.get("fn")
	name, ok := fnv.(string)
	if !ok {
		return failure("fn must be a string"), nil
	}
	argv, _ := req.get("args")
	rawArgs, ok := argv.([]any)
	if !ok {
		return failure("args must be a list"), nil
	}
	args := make([]any, len(rawArgs))
	for i, a := range rawArgs {
		if args[i], err = decode(a, true); err != nil {
			return failure("cannot decode input: %v", err), nil
		}
	}
	kwargs := &pyDict{}
	if kv, present := req.get("kwargs"); present {
		k, err := decode(kv, true)
		if err != nil {
			return failure("cannot decode input: %v", err), nil
		}
		d, ok := k.(*pyDict)
		if !ok {
			return failure("kwargs must be a map with string keys"), nil
		}
		for _, key := range d.keys {
			if _, ok := key.(string); !ok {
				return failure("kwargs must be a map with string keys"), nil
			}
		}
		kwargs = d
	}
	f, ok := functions[name]
	if !ok {
		return failure("unknown export %q", name), nil
	}
	pass, passKw, err := callArgs(f, args, kwargs)
	if err != nil {
		return failure("cannot bind arguments: %v", strings.TrimPrefix(err.Error(), errUnrep.Error()+": ")), nil
	}
	var result any
	bound, perr := bind(name, f, pass, passKw)
	if perr == nil {
		result, perr = f.call(bound)
	}

	// The functions do not mutate their arguments: what the driver records after the call is
	// the decoded input, omitted markers included.
	after := make([]any, len(args))
	for i, a := range args {
		after[i] = toJSON(encode(a))
	}
	var reply *jsonObj
	if perr != nil {
		reply = obj("error", obj("native", "*main.pyErr", "message", perr.message))
	} else {
		reply = obj("ok", toJSON(encode(result)))
	}
	reply.keys = append(reply.keys, "args_after", "kwargs_after", "stdout")
	reply.vals = append(reply.vals, after, toJSON(encode(kwargs)), "")
	return jsonText(reply), perr
}
