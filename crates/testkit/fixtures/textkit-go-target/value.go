package textkit

import (
	"encoding/base64"
	"errors"
	"fmt"
	"math"
	"math/big"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

// Python objects as the target sees them, mirroring the driver's rust-anything value codec:
//
//	None -> nil, bool -> bool, int -> *big.Int, float -> float64, str -> string,
//	bytes -> pyBytes, list -> pyList, tuple -> pyTuple, set -> pySet, dict -> *pyDict,
//	an omitted argument -> undefinedArg.
type (
	pyBytes []byte
	pyList  []any
	pyTuple []any
	pySet   []any
	pyDict  struct {
		keys []any
		vals []any
	}
	undefinedT struct{}
)

var undefinedArg = undefinedT{}

const (
	safeInt      = 1<<53 - 1
	undefinedTag = "$x-rust-anything-undefined"
	tupleTag     = "$x-rust-anything-tuple"
	setTag       = "$x-rust-anything-set"
	wideFloatTag = "$x-rust-anything-float"
)

var (
	intText      = regexp.MustCompile(`^(0|-?[1-9][0-9]*)$`)
	extensionTag = regexp.MustCompile(`^\$x-[a-z0-9][a-z0-9._/-]*$`)
	bigSafe      = big.NewInt(safeInt)
	errUnrep     = errors.New("unrepresentable")
)

// typeName is Python's `type(obj).__name__`.
func typeName(o any) string {
	switch o.(type) {
	case nil:
		return "NoneType"
	case bool:
		return "bool"
	case *big.Int:
		return "int"
	case float64:
		return "float"
	case string:
		return "str"
	case pyBytes:
		return "bytes"
	case pyList:
		return "list"
	case pyTuple:
		return "tuple"
	case pySet:
		return "set"
	case *pyDict:
		return "dict"
	case undefinedT:
		return "_Undefined"
	}
	panic(fmt.Sprintf("typeName: unexpected %T", o))
}

func unrep(format string, args ...any) error {
	return fmt.Errorf("%w: %s", errUnrep, fmt.Sprintf(format, args...))
}

// -- value -> object (the codec's `from_value`, with the driver's `check_json` limits) -------

// decode converts an ADR-015 value. `value` is false inside extension payloads, where the
// driver's JSON check also bounds `$float` payload numbers to 2^53-1.
func decode(v any, value bool) (any, error) {
	switch x := v.(type) {
	case nil, bool, string:
		return x, nil
	case jsonNum:
		if !isIntToken(x) {
			return nil, unrep("a JSON number with fraction, exponent or -0 is not a value; use $float")
		}
		n, _ := new(big.Int).SetString(string(x), 10)
		if n.CmpAbs(bigSafe) > 0 {
			return nil, unrep("short-form integer %s beyond 2^53-1; use $int", x)
		}
		return n, nil
	case []any:
		out := make(pyList, len(x))
		for i, item := range x {
			o, err := decode(item, value)
			if err != nil {
				return nil, err
			}
			out[i] = o
		}
		return out, nil
	case *jsonObj:
		return decodeTagged(x, value)
	}
	panic(fmt.Sprintf("decode: unexpected %T", v))
}

func decodeTagged(o *jsonObj, value bool) (any, error) {
	tag, native := "", false
	tags := 0
	for _, k := range o.keys {
		if strings.HasPrefix(k, "$") {
			tag = k
			tags++
		} else if k == "native" {
			native = true
		}
	}
	extra := 0
	if native {
		extra = 1
	}
	if tags != 1 || len(o.keys) != 1+extra {
		return nil, unrep("a JSON object must be one tag plus an optional native note")
	}
	if native {
		if n, _ := o.get("native"); !isString(n) {
			return nil, unrep("native note must be a string")
		}
	}
	p, _ := o.get(tag)
	switch tag {
	case "$null":
		if p == nil {
			return nil, nil
		}
	case "$bool":
		if b, ok := p.(bool); ok {
			return b, nil
		}
	case "$int":
		if s, ok := p.(string); ok && intText.MatchString(s) {
			n, _ := new(big.Int).SetString(s, 10)
			return n, nil
		}
	case "$float":
		return decodeFloat(p, value)
	case "$string":
		if s, ok := p.(string); ok {
			return s, nil
		}
	case "$bytes":
		if s, ok := p.(string); ok {
			raw, err := base64.StdEncoding.DecodeString(s)
			if err != nil || base64.StdEncoding.EncodeToString(raw) != s {
				return nil, unrep("$bytes payload is not canonical base64")
			}
			return pyBytes(raw), nil
		}
	case "$list":
		if items, ok := p.([]any); ok {
			return decode(items, value)
		}
	case "$map":
		if entries, ok := p.([]any); ok {
			return decodeMap(entries, value)
		}
	default:
		if extensionTag.MatchString(tag) {
			return decodeExtension(tag, p)
		}
	}
	return nil, unrep("invalid %s value", tag)
}

func isString(v any) bool {
	_, ok := v.(string)
	return ok
}

func decodeFloat(p any, value bool) (any, error) {
	switch x := p.(type) {
	case string:
		switch x {
		case "NaN":
			return math.NaN(), nil
		case "inf":
			return math.Inf(1), nil
		case "-inf":
			return math.Inf(-1), nil
		case "-0":
			return math.Copysign(0, -1), nil
		}
	case jsonNum:
		var f float64
		if isIntToken(x) {
			n, _ := new(big.Int).SetString(string(x), 10)
			if !value && n.CmpAbs(bigSafe) > 0 {
				return nil, unrep("plain JSON number beyond 2^53-1")
			}
			var ok bool
			if f, ok = intToFloat(n); !ok {
				return nil, unrep("$float payload is not finite as binary64")
			}
		} else {
			var err error
			f, err = strconv.ParseFloat(string(x), 64)
			if err != nil && !errors.Is(err, strconv.ErrRange) {
				return nil, unrep("invalid $float payload")
			}
			if !value && math.Abs(f) > safeInt {
				return nil, unrep("plain JSON number beyond 2^53-1")
			}
		}
		if !math.IsInf(f, 0) && !(f == 0 && math.Signbit(f)) {
			return f, nil
		}
	}
	return nil, unrep("invalid $float payload")
}

func decodeMap(entries []any, value bool) (any, error) {
	d := &pyDict{}
	seen := map[string]bool{}
	for _, e := range entries {
		pair, ok := e.([]any)
		if !ok || len(pair) != 2 {
			return nil, unrep("a $map entry must be a [key, value] pair")
		}
		k, err := decode(pair[0], value)
		if err != nil {
			return nil, err
		}
		h, ok := hashKey(k)
		if !ok {
			return nil, unrep("map key of type %s is not hashable", typeName(k))
		}
		if seen[h] {
			return nil, unrep("map key %s repeats or collides in Python", jsonText(pair[0]))
		}
		seen[h] = true
		v, err := decode(pair[1], value)
		if err != nil {
			return nil, err
		}
		d.keys = append(d.keys, k)
		d.vals = append(d.vals, v)
	}
	return d, nil
}

func decodeExtension(tag string, p any) (any, error) {
	switch tag {
	case undefinedTag:
		if p == true {
			return undefinedArg, nil
		}
	case wideFloatTag:
		if s, ok := p.(string); ok {
			f, err := strconv.ParseFloat(s, 64)
			if err == nil && !math.IsInf(f, 0) && math.Abs(f) > safeInt && pyFloatHex(f) == s {
				return f, nil
			}
		}
	case tupleTag:
		if items, ok := p.([]any); ok {
			l, err := decode(items, false)
			if err != nil {
				return nil, err
			}
			return pyTuple(l.(pyList)), nil
		}
	case setTag:
		if items, ok := p.([]any); ok {
			l, err := decode(items, false)
			if err != nil {
				return nil, err
			}
			seen := map[string]bool{}
			for _, item := range l.(pyList) {
				h, ok := hashKey(item)
				if !ok {
					return nil, unrep("set element is not hashable")
				}
				if seen[h] {
					return nil, unrep("set elements repeat")
				}
				seen[h] = true
			}
			return pySet(l.(pyList)), nil
		}
	default:
		return nil, unrep("extension tag %s needs another codec", tag)
	}
	return nil, unrep("invalid %s payload", tag)
}

// hashKey is the identity of a hashable object under Python `==` as dicts and sets use it:
// True == 1 == 1.0, -0.0 == 0, and every decoded NaN is the same object.
func hashKey(o any) (string, bool) {
	switch x := o.(type) {
	case nil:
		return "N", true
	case bool:
		if x {
			return "I1", true
		}
		return "I0", true
	case *big.Int:
		return "I" + x.String(), true
	case float64:
		switch {
		case math.IsNaN(x):
			return "NaN", true
		case math.IsInf(x, 0) || x != math.Trunc(x):
			return "F" + strconv.FormatFloat(x, 'g', -1, 64), true
		}
		n, _ := big.NewFloat(x).Int(nil)
		return "I" + n.String(), true
	case string:
		return "S" + strconv.Quote(x), true
	case pyBytes:
		return "B" + strconv.Quote(string(x)), true
	case undefinedT:
		return "U", true
	case pyTuple:
		parts := make([]string, len(x))
		for i, item := range x {
			h, ok := hashKey(item)
			if !ok {
				return "", false
			}
			parts[i] = h
		}
		return "T(" + strings.Join(parts, ",") + ")", true
	}
	return "", false
}

// -- object -> value (the codec's `to_value`) --------------------------------------------------

// floatVal and wideFloatVal are encoded floats; the writer renders them as tagged objects.
type (
	floatVal     float64
	wideFloatVal float64
)

func encode(o any) any {
	switch x := o.(type) {
	case nil, bool, string:
		return x
	case *big.Int:
		if x.CmpAbs(bigSafe) <= 0 {
			return jsonNum(x.String())
		}
		return obj("$int", x.String())
	case float64:
		return floatVal(x)
	case pyBytes:
		return obj("$bytes", base64.StdEncoding.EncodeToString(x))
	case undefinedT:
		return obj(undefinedTag, true)
	case pyList:
		out := make([]any, len(x))
		for i, item := range x {
			out[i] = encode(item)
		}
		return out
	case pyTuple:
		out := make([]any, len(x))
		for i, item := range x {
			out[i] = packWide(encode(item))
		}
		return obj(tupleTag, out)
	case pySet:
		// Sorted by canonical text, as the codec writes sets.
		type item struct {
			text  string
			value any
		}
		items := make([]item, len(x))
		for i, o := range x {
			v := packWide(encode(o))
			items[i] = item{valueText(v), v}
		}
		sort.Slice(items, func(i, j int) bool { return items[i].text < items[j].text })
		out := make([]any, len(items))
		for i := range items {
			out[i] = items[i].value
		}
		return obj(setTag, out)
	case *pyDict:
		entries := make([]any, len(x.keys))
		for i := range x.keys {
			entries[i] = []any{encode(x.keys[i]), encode(x.vals[i])}
		}
		return obj("$map", entries)
	}
	panic(fmt.Sprintf("encode: unexpected %T", o))
}

// packWide replaces finite floats beyond 2^53-1 inside a tuple or set item with the
// rust-anything binary64 hex form, descending into lists and map entries.
func packWide(v any) any {
	switch x := v.(type) {
	case floatVal:
		f := float64(x)
		if !math.IsNaN(f) && !math.IsInf(f, 0) && math.Abs(f) > safeInt {
			return wideFloatVal(f)
		}
	case []any:
		for i := range x {
			x[i] = packWide(x[i])
		}
	case *jsonObj:
		if len(x.keys) == 1 && x.keys[0] == "$map" {
			for _, e := range x.vals[0].([]any) {
				packWide(e)
			}
		}
	}
	return v
}

// toJSON lowers encoded floats to plain JSON for writing.
func toJSON(v any) any {
	switch x := v.(type) {
	case floatVal:
		return obj("$float", floatPayload(float64(x)))
	case wideFloatVal:
		return obj(wideFloatTag, pyFloatHex(float64(x)))
	case []any:
		out := make([]any, len(x))
		for i := range x {
			out[i] = toJSON(x[i])
		}
		return out
	case *jsonObj:
		out := &jsonObj{keys: x.keys, vals: make([]any, len(x.vals))}
		for i := range x.vals {
			out.vals[i] = toJSON(x.vals[i])
		}
		return out
	}
	return v
}

func valueText(v any) string { return jsonText(toJSON(v)) }

func floatPayload(x float64) any {
	switch {
	case math.IsNaN(x):
		return "NaN"
	case math.IsInf(x, 1):
		return "inf"
	case math.IsInf(x, -1):
		return "-inf"
	case x == 0 && math.Signbit(x):
		return "-0"
	}
	return jsonNum(esNumber(x))
}

// esNumber is ECMAScript Number::toString of a finite binary64, as RFC 8785 requires.
func esNumber(x float64) string {
	if x == 0 {
		return "0"
	}
	sign := ""
	if x < 0 {
		sign, x = "-", -x
	}
	mantissa, exp, _ := strings.Cut(strconv.FormatFloat(x, 'e', -1, 64), "e")
	digits := strings.Replace(mantissa, ".", "", 1)
	e, _ := strconv.Atoi(exp)
	k, n := len(digits), e+1
	var text string
	switch {
	case k <= n && n <= 21:
		text = digits + strings.Repeat("0", n-k)
	case 0 < n && n <= 21:
		text = digits[:n] + "." + digits[n:]
	case -6 < n && n <= 0:
		text = "0." + strings.Repeat("0", -n) + digits
	default:
		text = digits[:1]
		if k > 1 {
			text += "." + digits[1:]
		}
		if n-1 >= 0 {
			text += "e+" + strconv.Itoa(n-1)
		} else {
			text += "e-" + strconv.Itoa(1-n)
		}
	}
	return sign + text
}

// pyFloatHex is Python `float.hex()` for a finite, normal binary64.
func pyFloatHex(x float64) string {
	sign := ""
	if math.Signbit(x) {
		sign, x = "-", -x
	}
	bits := math.Float64bits(x)
	exp := int(bits>>52) - 1023
	return fmt.Sprintf("%s0x1.%013xp%+d", sign, bits&(1<<52-1), exp)
}

// intToFloat is Python `float(int)`: correctly rounded; false when it overflows.
func intToFloat(n *big.Int) (float64, bool) {
	f, _ := new(big.Float).SetInt(n).Float64()
	return f, !math.IsInf(f, 0)
}
