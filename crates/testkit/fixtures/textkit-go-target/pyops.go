package textkit

import (
	"fmt"
	"math"
	"math/big"
	"strings"
	"unicode"
	"unicode/utf8"
)

// pyErr is a Python exception: its class name and message.
type pyErr struct {
	label   string
	message string
}

func (e *pyErr) Error() string { return e.label + ": " + e.message }

func raise(label, format string, args ...any) *pyErr {
	return &pyErr{label, fmt.Sprintf(format, args...)}
}

// asInt returns an int or bool as an int (bool is a subclass of int in Python).
func asInt(o any) (*big.Int, bool) {
	switch x := o.(type) {
	case *big.Int:
		return x, true
	case bool:
		if x {
			return big.NewInt(1), true
		}
		return big.NewInt(0), true
	}
	return nil, false
}

// cmpNum compares two Python numbers exactly, as int/float comparison does. ok is false for
// non-numbers; unordered is true when a NaN takes part.
func cmpNum(a, b any) (c int, unordered, ok bool) {
	ai, aInt := asInt(a)
	bi, bInt := asInt(b)
	af, aFloat := a.(float64)
	bf, bFloat := b.(float64)
	switch {
	case aInt && bInt:
		return ai.Cmp(bi), false, true
	case (aInt || aFloat) && (bInt || bFloat):
		if (aFloat && math.IsNaN(af)) || (bFloat && math.IsNaN(bf)) {
			return 0, true, true
		}
		return numFloat(ai, af, aInt).Cmp(numFloat(bi, bf, bInt)), false, true
	}
	return 0, false, false
}

// numFloat is an exact big.Float for an int or a non-NaN float (infinities included).
func numFloat(i *big.Int, f float64, isInt bool) *big.Float {
	if isInt {
		return new(big.Float).SetInt(i)
	}
	return big.NewFloat(f)
}

// compare implements `a OP b` for an ordering operator, raising TypeError like Python.
func compare(op string, a, b any) (bool, *pyErr) {
	c, unordered, ok := cmpNum(a, b)
	if !ok {
		return false, raise("TypeError", "'%s' not supported between instances of '%s' and '%s'", op, typeName(a), typeName(b))
	}
	if unordered {
		return false, nil
	}
	switch op {
	case "<=":
		return c <= 0, nil
	case ">=":
		return c >= 0, nil
	}
	panic("compare: unknown operator " + op)
}

func toFloat(o any) (float64, *pyErr) {
	if f, ok := o.(float64); ok {
		return f, nil
	}
	n, _ := asInt(o)
	f, ok := intToFloat(n)
	if !ok {
		return 0, raise("OverflowError", "int too large to convert to float")
	}
	return f, nil
}

// neg is unary `-`.
func neg(o any) (any, *pyErr) {
	if n, ok := asInt(o); ok {
		return new(big.Int).Neg(n), nil
	}
	if f, ok := o.(float64); ok {
		return -f, nil
	}
	return nil, raise("TypeError", "bad operand type for unary -: '%s'", typeName(o))
}

func isNumber(o any) bool {
	_, isInt := asInt(o)
	_, isFloat := o.(float64)
	return isInt || isFloat
}

// add is binary `+` on numbers; anything else raises TypeError.
func add(a, b any) (any, *pyErr) {
	if !isNumber(a) || !isNumber(b) {
		return nil, raise("TypeError", "unsupported operand type(s) for +: '%s' and '%s'", typeName(a), typeName(b))
	}
	ai, aInt := asInt(a)
	bi, bInt := asInt(b)
	if aInt && bInt {
		return new(big.Int).Add(ai, bi), nil
	}
	x, err := toFloat(a)
	if err != nil {
		return nil, err
	}
	y, err := toFloat(b)
	if err != nil {
		return nil, err
	}
	return x + y, nil
}

// floorDiv is binary `//` on numbers.
func floorDiv(a, b any) (any, *pyErr) {
	if !isNumber(a) || !isNumber(b) {
		return nil, raise("TypeError", "unsupported operand type(s) for //: '%s' and '%s'", typeName(a), typeName(b))
	}
	ai, aInt := asInt(a)
	bi, bInt := asInt(b)
	if aInt && bInt {
		if bi.Sign() == 0 {
			return nil, raise("ZeroDivisionError", "division by zero")
		}
		return floorDivInt(ai, bi), nil
	}
	x, err := toFloat(a)
	if err != nil {
		return nil, err
	}
	y, err := toFloat(b)
	if err != nil {
		return nil, err
	}
	if y == 0 {
		return nil, raise("ZeroDivisionError", "division by zero")
	}
	return floatFloorDiv(x, y), nil
}

// floatFloorDiv is CPython's `_float_div_mod` floor quotient.
func floatFloorDiv(vx, wx float64) float64 {
	mod := math.Mod(vx, wx)
	div := (vx - mod) / wx
	if mod != 0 && (wx < 0) != (mod < 0) {
		div -= 1.0
	}
	if div != 0 {
		floor := math.Floor(div)
		if div-floor > 0.5 {
			floor += 1.0
		}
		return floor
	}
	return math.Copysign(0, vx/wx)
}

// trueDivLen is `total / n` for the result of `sum()` and a length.
func trueDivLen(total any, n int) (any, *pyErr) {
	if n == 0 {
		return nil, raise("ZeroDivisionError", "division by zero")
	}
	if f, ok := total.(float64); ok {
		return f / float64(n), nil
	}
	t, _ := asInt(total)
	// int / int is correctly rounded.
	q, _ := new(big.Rat).SetFrac(t, big.NewInt(int64(n))).Float64()
	if math.IsInf(q, 0) {
		return nil, raise("OverflowError", "integer division result too large for a float")
	}
	return q, nil
}

// pySum is CPython 3.14 `sum(items)` with start 0: an exact int phase while items are ints or
// bools that fit 64 bits, then a float phase with Neumaier compensation over floats, ints and
// bools, then plain `+` from the first other item on.
func pySum(items []any) (any, *pyErr) {
	i := 0
	var iResult int64
	var result any
	for ; i < len(items); i++ {
		if b, ok := asInt(items[i]); ok && b.IsInt64() {
			v := b.Int64()
			if (iResult >= 0 && v <= math.MaxInt64-iResult) || (iResult < 0 && v >= math.MinInt64-iResult) {
				iResult += v
				continue
			}
		}
		break
	}
	result = big.NewInt(iResult)
	if i == len(items) {
		return result, nil
	}
	var err *pyErr
	if result, err = add(result, items[i]); err != nil {
		return nil, err
	}
	i++
	if f, ok := result.(float64); ok {
		c := 0.0
	floats:
		for ; i < len(items); i++ {
			switch x := items[i].(type) {
			case float64:
				f, c = neumaierStep(f, c, x)
			case *big.Int, bool:
				v, err := toFloat(x)
				if err != nil {
					return nil, err
				}
				f, c = neumaierStep(f, c, v)
			default:
				break floats
			}
		}
		if c != 0 && !math.IsInf(c, 0) && !math.IsNaN(c) {
			f += c
		}
		result = f
		if i == len(items) {
			return result, nil
		}
	}
	for ; i < len(items); i++ {
		if result, err = add(result, items[i]); err != nil {
			return nil, err
		}
	}
	return result, nil
}

// iterate is `iter(o)` drained: str yields one-character strs, bytes yields ints, a dict its keys.
func iterate(o any) ([]any, *pyErr) {
	switch x := o.(type) {
	case pyList:
		return x, nil
	case pyTuple:
		return x, nil
	case pySet:
		return x, nil
	case *pyDict:
		return x.keys, nil
	case string:
		out := make([]any, 0, len(x))
		for _, r := range x {
			out = append(out, string(r))
		}
		return out, nil
	case pyBytes:
		out := make([]any, len(x))
		for i, c := range x {
			out[i] = big.NewInt(int64(c))
		}
		return out, nil
	}
	return nil, raise("TypeError", "'%s' object is not iterable", typeName(o))
}

// length is `len(o)`.
func length(o any) (int, *pyErr) {
	switch x := o.(type) {
	case pyList:
		return len(x), nil
	case pyTuple:
		return len(x), nil
	case pySet:
		return len(x), nil
	case *pyDict:
		return len(x.keys), nil
	case string:
		return utf8.RuneCountInString(x), nil
	case pyBytes:
		return len(x), nil
	}
	return 0, raise("TypeError", "object of type '%s' has no len()", typeName(o))
}

// sliceIndex converts a slice bound like `__index__`.
func sliceIndex(o any) (*big.Int, *pyErr) {
	if n, ok := asInt(o); ok {
		return n, nil
	}
	return nil, raise("TypeError", "slice indices must be integers or None or have an __index__ method")
}

// clampIndex resolves a Python slice bound against a length: negative counts from the end.
func clampIndex(n int, at *big.Int) int {
	length := big.NewInt(int64(n))
	if at.Sign() < 0 {
		at = new(big.Int).Add(at, length)
		if at.Sign() < 0 {
			return 0
		}
	}
	if at.Cmp(length) > 0 {
		return n
	}
	return int(at.Int64())
}

// sliceSeq is `o[start:stop]` with resolved bounds 0 <= start <= stop <= len(o), for every
// sized type but dict (whose subscript is a key lookup).
func sliceSeq(o any, start, stop int) (any, *pyErr) {
	switch x := o.(type) {
	case pyList:
		return append(pyList{}, x[start:stop]...), nil
	case pyTuple:
		return append(pyTuple{}, x[start:stop]...), nil
	case string:
		return string([]rune(x)[start:stop]), nil
	case pyBytes:
		return append(pyBytes{}, x[start:stop]...), nil
	}
	return nil, raise("TypeError", "'%s' object is not subscriptable", typeName(o))
}

// isSpace is Python `str.isspace()` for one character (it includes U+001C..U+001F).
func isSpace(r rune) bool {
	return unicode.IsSpace(r) || (r >= 0x1c && r <= 0x1f)
}

// isAlnum is Python `str.isalnum()` for one character: letters and numbers by category.
func isAlnum(r rune) bool {
	return unicode.In(r, unicode.L, unicode.Nd, unicode.Nl, unicode.No)
}

// pyLower is Python `str.lower()`: the full lowercase mapping (U+0130 is the one
// unconditional multi-character entry) and CPython's final-sigma rule.
func pyLower(s string) string {
	runes := []rune(s)
	var b strings.Builder
	b.Grow(len(s))
	for i, r := range runes {
		switch r {
		case 'Σ':
			if finalSigma(runes, i) {
				b.WriteRune('ς')
			} else {
				b.WriteRune('σ')
			}
		case 'İ':
			b.WriteString("i\u0307")
		default:
			b.WriteRune(unicode.ToLower(r))
		}
	}
	return b.String()
}

// finalSigma is CPython's `handle_capital_sigma`: a cased character before the sigma, skipping
// case-ignorable ones, and no cased character after it, skipping case-ignorable ones.
func finalSigma(runes []rune, i int) bool {
	j := i - 1
	for j >= 0 && isCaseIgnorable(runes[j]) {
		j--
	}
	if j < 0 || !isCased(runes[j]) {
		return false
	}
	j = i + 1
	for j < len(runes) && isCaseIgnorable(runes[j]) {
		j++
	}
	return j == len(runes) || !isCased(runes[j])
}

// isCased is the Unicode Cased property. U+0295 is Ll, so cased, in Python 3.14's Unicode 16
// data; newer Unicode makes it Lo.
func isCased(r rune) bool {
	return r == 0x0295 || unicode.In(r, unicode.Lu, unicode.Ll, unicode.Lt, unicode.Other_Lowercase, unicode.Other_Uppercase)
}

// isCaseIgnorable is the Unicode Case_Ignorable property: Mn, Me, Cf, Lm, Sk, and the
// Word_Break classes MidLetter, MidNumLet and Single_Quote.
func isCaseIgnorable(r rune) bool {
	switch r {
	case '\'', '.', ':', 0x00b7, 0x0387, 0x055f, 0x05f4, 0x2018, 0x2019, 0x2024, 0x2027,
		0xfe13, 0xfe52, 0xfe55, 0xff07, 0xff0e, 0xff1a:
		return true
	}
	return unicode.In(r, unicode.Mn, unicode.Me, unicode.Cf, unicode.Lm, unicode.Sk)
}

// pySplit is Python `str.split()` without arguments.
func pySplit(s string) []string {
	return strings.FieldsFunc(s, isSpace)
}

// bytesSplit is Python `bytes.split()` without arguments: ASCII whitespace.
func bytesSplit(b []byte) []string {
	return strings.FieldsFunc(string(b), func(r rune) bool {
		return r == ' ' || (r >= '\t' && r <= '\r')
	})
}
