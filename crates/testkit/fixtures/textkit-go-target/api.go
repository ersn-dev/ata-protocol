package textkit

import (
	"fmt"
	"strings"
)

// Call answers one call request (`{"fn", "args", "kwargs"}`) with its reply object: the
// interface the textkit-go driver links against.
func Call(request []byte) []byte {
	reply, _ := eval(request)
	return []byte(reply)
}

func failure(format string, args ...any) string {
	return jsonText(obj("failure", fmt.Sprintf(format, args...)))
}

// eval answers one call request and returns any raised *pyErr.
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
		reply = obj("error", obj("kind", errorKind(perr.label), "native", "*textkit.pyErr", "message", perr.message))
	} else {
		reply = obj("ok", toJSON(encode(result)))
	}
	reply.keys = append(reply.keys, "args_after", "kwargs_after", "stdout")
	reply.vals = append(reply.vals, after, toJSON(encode(kwargs)), "")
	return jsonText(reply), perr
}

func errorKind(label string) string {
	switch label {
	case "ValueError":
		return "x-value-error"
	case "TypeError":
		return "x-type-error"
	case "AttributeError":
		return "x-attribute-error"
	case "KeyError":
		return "x-key-error"
	case "ZeroDivisionError":
		return "x-zero-division"
	case "OverflowError":
		return "x-overflow"
	case "IndexError":
		return "x-index-error"
	default:
		return "error"
	}
}
