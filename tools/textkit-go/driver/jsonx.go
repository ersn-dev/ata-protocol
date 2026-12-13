package driver

import (
	"bytes"
	"encoding/base64"
	"errors"
	"fmt"
	"math"
	"math/big"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf16"
	"unicode/utf8"
)

// A strict JSON reader that keeps what encoding/json drops: member order, duplicate members,
// lone surrogate escapes, number spelling, and each value's source span, so ADR-015 values
// can be validated and passed through verbatim.

type kind uint8

const (
	jNull kind = iota
	jBool
	jNum
	jStr
	jArr
	jObj
)

type node struct {
	kind  kind
	raw   []byte // exact source text of this value
	b     bool   // jBool
	s     string // jStr: decoded text (lone surrogates as U+FFFD); jNum: the token
	lone  bool   // jStr: held a lone surrogate escape; jObj: a member name did
	keys  []string
	items []*node // jArr items, or jObj member values parallel to keys
}

// member returns the value of an object member, or nil.
func (n *node) member(key string) *node {
	for i, k := range n.keys {
		if k == key {
			return n.items[i]
		}
	}
	return nil
}

// maxDepth bounds nesting (ADR-015 floor: 1024) so validators may recurse safely.
const maxDepth = 10000

type parser struct {
	data  []byte
	pos   int
	depth int
}

func parseJSON(data []byte) (*node, error) {
	if !utf8.Valid(data) {
		return nil, errors.New("input is not UTF-8")
	}
	p := &parser{data: data}
	p.space()
	n, err := p.value()
	if err != nil {
		return nil, err
	}
	p.space()
	if p.pos != len(p.data) {
		return nil, p.errorf("extra data")
	}
	return n, nil
}

func (p *parser) errorf(format string, a ...any) error {
	return fmt.Errorf("%s at byte %d", fmt.Sprintf(format, a...), p.pos)
}

func (p *parser) peek() byte {
	if p.pos < len(p.data) {
		return p.data[p.pos]
	}
	return 0
}

func (p *parser) space() {
	for p.pos < len(p.data) {
		switch p.data[p.pos] {
		case ' ', '\t', '\n', '\r':
			p.pos++
		default:
			return
		}
	}
}

func (p *parser) value() (*node, error) {
	start := p.pos
	var n *node
	var err error
	switch c := p.peek(); {
	case c == '{':
		n, err = p.container(jObj, '}')
	case c == '[':
		n, err = p.container(jArr, ']')
	case c == '"':
		n = &node{kind: jStr}
		n.s, n.lone, err = p.str()
	case c == '-' || isDigit(c):
		n, err = p.number()
	default:
		n, err = p.literal()
	}
	if err != nil {
		return nil, err
	}
	n.raw = p.data[start:p.pos]
	return n, nil
}

func (p *parser) literal() (*node, error) {
	rest := p.data[p.pos:]
	switch {
	case bytes.HasPrefix(rest, []byte("null")):
		p.pos += 4
		return &node{kind: jNull}, nil
	case bytes.HasPrefix(rest, []byte("true")):
		p.pos += 4
		return &node{kind: jBool, b: true}, nil
	case bytes.HasPrefix(rest, []byte("false")):
		p.pos += 5
		return &node{kind: jBool}, nil
	}
	return nil, p.errorf("invalid value")
}

func isDigit(c byte) bool { return c >= '0' && c <= '9' }

func (p *parser) digits() error {
	if !isDigit(p.peek()) {
		return p.errorf("invalid number")
	}
	for isDigit(p.peek()) {
		p.pos++
	}
	return nil
}

func (p *parser) number() (*node, error) {
	start := p.pos
	if p.peek() == '-' {
		p.pos++
	}
	if p.peek() == '0' {
		p.pos++
	} else if err := p.digits(); err != nil {
		return nil, err
	}
	if p.peek() == '.' {
		p.pos++
		if err := p.digits(); err != nil {
			return nil, err
		}
	}
	if c := p.peek(); c == 'e' || c == 'E' {
		p.pos++
		if c := p.peek(); c == '+' || c == '-' {
			p.pos++
		}
		if err := p.digits(); err != nil {
			return nil, err
		}
	}
	return &node{kind: jNum, s: string(p.data[start:p.pos])}, nil
}

func (p *parser) hex4() (rune, error) {
	if p.pos+4 > len(p.data) {
		return 0, p.errorf("invalid \\u escape")
	}
	v, err := strconv.ParseUint(string(p.data[p.pos:p.pos+4]), 16, 32)
	if err != nil {
		return 0, p.errorf("invalid \\u escape")
	}
	p.pos += 4
	return rune(v), nil
}

func (p *parser) str() (string, bool, error) {
	p.pos++ // opening quote
	var sb strings.Builder
	lone := false
	for {
		if p.pos >= len(p.data) {
			return "", false, p.errorf("unterminated string")
		}
		switch c := p.data[p.pos]; {
		case c == '"':
			p.pos++
			return sb.String(), lone, nil
		case c < 0x20:
			return "", false, p.errorf("control character in string")
		case c != '\\':
			start := p.pos
			for p.pos < len(p.data) && p.data[p.pos] != '"' && p.data[p.pos] != '\\' && p.data[p.pos] >= 0x20 {
				p.pos++
			}
			sb.Write(p.data[start:p.pos])
		default:
			p.pos++
			e := p.peek()
			p.pos++
			switch e {
			case '"', '\\', '/':
				sb.WriteByte(e)
			case 'b':
				sb.WriteByte('\b')
			case 'f':
				sb.WriteByte('\f')
			case 'n':
				sb.WriteByte('\n')
			case 'r':
				sb.WriteByte('\r')
			case 't':
				sb.WriteByte('\t')
			case 'u':
				r, err := p.hex4()
				if err != nil {
					return "", false, err
				}
				if utf16.IsSurrogate(r) {
					r = p.lowSurrogate(r)
					if r == utf8.RuneError {
						lone = true
					}
				}
				sb.WriteRune(r)
			default:
				p.pos--
				return "", false, p.errorf("invalid escape")
			}
		}
	}
}

// lowSurrogate pairs a high surrogate with a following `\uDC00`..`\uDFFF` escape, or returns
// U+FFFD for a lone surrogate, leaving the next escape unread.
func (p *parser) lowSurrogate(high rune) rune {
	if high >= 0xDC00 || !bytes.HasPrefix(p.data[p.pos:], []byte(`\u`)) {
		return utf8.RuneError
	}
	save := p.pos
	p.pos += 2
	low, err := p.hex4()
	if err != nil || low < 0xDC00 || low > 0xDFFF {
		p.pos = save
		return utf8.RuneError
	}
	return utf16.DecodeRune(high, low)
}

func (p *parser) container(k kind, end byte) (*node, error) {
	if p.depth++; p.depth > maxDepth {
		return nil, p.errorf("nesting deeper than %d", maxDepth)
	}
	p.pos++
	n := &node{kind: k}
	p.space()
	if p.peek() == end {
		p.pos++
		p.depth--
		return n, nil
	}
	for {
		p.space()
		if k == jObj {
			if p.peek() != '"' {
				return nil, p.errorf("expected a member name")
			}
			key, lone, err := p.str()
			if err != nil {
				return nil, err
			}
			if n.member(key) != nil {
				return nil, p.errorf("duplicate member %s", pyRepr(key))
			}
			n.lone = n.lone || lone
			n.keys = append(n.keys, key)
			p.space()
			if p.peek() != ':' {
				return nil, p.errorf("expected ':'")
			}
			p.pos++
			p.space()
		}
		v, err := p.value()
		if err != nil {
			return nil, err
		}
		n.items = append(n.items, v)
		p.space()
		switch p.peek() {
		case ',':
			p.pos++
		case end:
			p.pos++
			p.depth--
			return n, nil
		default:
			return nil, p.errorf("expected ',' or '%c'", end)
		}
	}
}

// -- writer ----------------------------------------------------------------------------------

// appendString writes s as a JSON string with RFC 8785 escaping.
func appendString(b []byte, s string) []byte {
	const hex = "0123456789abcdef"
	b = append(b, '"')
	for i := range len(s) {
		switch c := s[i]; c {
		case '"', '\\':
			b = append(b, '\\', c)
		case '\b':
			b = append(b, '\\', 'b')
		case '\f':
			b = append(b, '\\', 'f')
		case '\n':
			b = append(b, '\\', 'n')
		case '\r':
			b = append(b, '\\', 'r')
		case '\t':
			b = append(b, '\\', 't')
		default:
			if c < 0x20 {
				b = append(b, '\\', 'u', '0', '0', hex[c>>4], hex[c&0xf])
			} else {
				b = append(b, c)
			}
		}
	}
	return append(b, '"')
}

// pyRepr renders text the way Python's repr quotes a str in driver.py messages.
func pyRepr(s string) string {
	quote := "'"
	if strings.Contains(s, "'") && !strings.Contains(s, `"`) {
		quote = `"`
	}
	s = strings.ReplaceAll(s, `\`, `\\`)
	if quote == "'" {
		s = strings.ReplaceAll(s, "'", `\'`)
	}
	return quote + s + quote
}

// nodeRepr renders a JSON value for a message: strings as pyRepr, absent as None.
func nodeRepr(n *node) string {
	switch {
	case n == nil || n.kind == jNull:
		return "None"
	case n.kind == jStr:
		return pyRepr(n.s)
	case n.kind == jBool && n.b:
		return "True"
	case n.kind == jBool:
		return "False"
	}
	return string(n.raw)
}

// -- ADR-015 checks --------------------------------------------------------------------------

const safeInt = 1<<53 - 1

var (
	intText    = regexp.MustCompile(`^(0|-?[1-9][0-9]*)$`)
	extTag     = regexp.MustCompile(`^\$x-[a-z0-9][a-z0-9._/-]*$`)
	errLone    = errors.New("string holds a lone surrogate")
	floatNames = map[string]bool{"NaN": true, "inf": true, "-inf": true, "-0": true}
)

func isIntToken(s string) bool { return s != "-0" && !strings.ContainsAny(s, ".eE") }

// checkPlain enforces the portable plain-JSON limits (data-model §1.5) on JSON outside value
// positions: scalar-value strings and numbers within 2^53-1 after rounding to binary64.
func checkPlain(n *node) error {
	switch n.kind {
	case jStr:
		if n.lone {
			return errLone
		}
	case jNum:
		f, _ := strconv.ParseFloat(n.s, 64)
		if math.IsInf(f, 0) || math.Abs(f) > safeInt {
			return errors.New("plain JSON number is non-finite or beyond 2^53-1")
		}
	case jArr, jObj:
		if n.lone {
			return errLone
		}
		for _, x := range n.items {
			if err := checkPlain(x); err != nil {
				return err
			}
		}
	}
	return nil
}

// checkValue validates n as one ADR-015 value (data-model §1.2), short or tagged form.
// Extension payloads are checked as plain JSON only: their meaning is the target's business.
func checkValue(n *node) error {
	switch n.kind {
	case jStr:
		if n.lone {
			return errLone
		}
	case jNum:
		if !isIntToken(n.s) {
			return errors.New("a JSON number with fraction, exponent or -0 is not a value; use $float")
		}
		if v, err := strconv.ParseInt(n.s, 10, 64); err != nil || v > safeInt || v < -safeInt {
			return fmt.Errorf("short-form integer %s beyond 2^53-1; use $int", n.s)
		}
	case jArr:
		for _, x := range n.items {
			if err := checkValue(x); err != nil {
				return err
			}
		}
	case jObj:
		return checkTagged(n)
	}
	return nil
}

// tagOf returns the single `$` member name of a tagged object and whether the object is
// exactly that tag plus an optional `native` note.
func tagOf(n *node) (string, bool) {
	tag, tags := "", 0
	for _, k := range n.keys {
		if strings.HasPrefix(k, "$") {
			tag, tags = k, tags+1
		}
	}
	want := 1
	if n.member("native") != nil {
		want = 2
	}
	return tag, tags == 1 && len(n.keys) == want
}

func checkTagged(n *node) error {
	if n.lone {
		return errLone
	}
	tag, ok := tagOf(n)
	if !ok {
		return errors.New("a JSON object must be one tag plus an optional native note")
	}
	if note := n.member("native"); note != nil && (note.kind != jStr || note.lone) {
		return errors.New("native note must be a string")
	}
	p := n.member(tag)
	switch {
	case tag == "$null" && p.kind == jNull, tag == "$bool" && p.kind == jBool:
		return nil
	case tag == "$int" && p.kind == jStr && intText.MatchString(p.s):
		return nil
	case tag == "$float":
		return checkFloat(p)
	case tag == "$string" && p.kind == jStr:
		if p.lone {
			return errLone
		}
		return nil
	case tag == "$bytes" && p.kind == jStr:
		return checkBytes(p.s)
	case tag == "$list" && p.kind == jArr:
		return checkValue(p)
	case tag == "$map" && p.kind == jArr:
		return checkMap(p.items)
	case extTag.MatchString(tag):
		return checkPlain(p)
	}
	return fmt.Errorf("invalid %s value", tag)
}

func checkFloat(p *node) error {
	switch p.kind {
	case jStr:
		if floatNames[p.s] {
			return nil
		}
	case jNum:
		f, _ := strconv.ParseFloat(p.s, 64)
		if math.IsInf(f, 0) {
			return errors.New("$float payload is not finite as binary64")
		}
		if f != 0 || !math.Signbit(f) {
			return nil
		}
	}
	return errors.New("invalid $float payload")
}

func checkBytes(s string) error {
	raw, err := base64.StdEncoding.Strict().DecodeString(s)
	if err != nil {
		return errors.New("$bytes payload is not base64")
	}
	if base64.StdEncoding.EncodeToString(raw) != s {
		return errors.New("$bytes payload must be padded with zero trailing bits")
	}
	return nil
}

func checkMap(entries []*node) error {
	seen := make(map[string]bool, len(entries))
	for _, entry := range entries {
		if entry.kind != jArr || len(entry.items) != 2 {
			return errors.New("a $map entry must be a [key, value] pair")
		}
		for _, x := range entry.items {
			if err := checkValue(x); err != nil {
				return err
			}
		}
		id := identity(entry.items[0])
		if seen[id] {
			return fmt.Errorf("map key %s repeats", entry.items[0].raw)
		}
		seen[id] = true
	}
	return nil
}

// identity is a self-delimiting text equal for two valid values exactly when they are the
// same ADR-015 value, whatever their short or tagged spelling and native notes.
func identity(n *node) string {
	var b strings.Builder
	writeIdentity(&b, n)
	return b.String()
}

func writeIdentity(b *strings.Builder, n *node) {
	lengthText := func(prefix byte, s string) {
		fmt.Fprintf(b, "%c%d:%s", prefix, len(s), s)
	}
	items := func(prefix byte, xs []*node) {
		fmt.Fprintf(b, "%c%d:", prefix, len(xs))
		for _, x := range xs {
			writeIdentity(b, x)
		}
	}
	switch n.kind {
	case jNull:
		b.WriteByte('n')
	case jBool:
		b.WriteString(strconv.FormatBool(n.b)[:1])
	case jNum:
		lengthText('i', n.s)
	case jStr:
		lengthText('s', n.s)
	case jArr:
		items('l', n.items)
	case jObj:
		tag, _ := tagOf(n)
		p := n.member(tag)
		switch tag {
		case "$null", "$bool", "$string", "$list":
			writeIdentity(b, p)
		case "$int":
			v, _ := new(big.Int).SetString(p.s, 10)
			lengthText('i', v.String())
		case "$float":
			text := p.s
			if p.kind == jNum {
				f, _ := strconv.ParseFloat(p.s, 64)
				text = strconv.FormatFloat(f, 'g', -1, 64)
			}
			lengthText('d', text)
		case "$bytes":
			lengthText('b', p.s)
		case "$map":
			fmt.Fprintf(b, "m%d:", len(p.items))
			for _, entry := range p.items {
				writeIdentity(b, entry.items[0])
				writeIdentity(b, entry.items[1])
			}
		default:
			var compact bytes.Buffer
			compactJSON(&compact, p)
			lengthText('x', tag+"\x00"+compact.String())
		}
	}
}

// compactJSON writes n without insignificant whitespace (extension payload identity).
func compactJSON(out *bytes.Buffer, n *node) {
	switch n.kind {
	case jStr:
		out.Write(appendString(nil, n.s))
	case jArr:
		out.WriteByte('[')
		for i, x := range n.items {
			if i > 0 {
				out.WriteByte(',')
			}
			compactJSON(out, x)
		}
		out.WriteByte(']')
	case jObj:
		out.WriteByte('{')
		for i, k := range n.keys {
			if i > 0 {
				out.WriteByte(',')
			}
			out.Write(appendString(nil, k))
			out.WriteByte(':')
			compactJSON(out, n.items[i])
		}
		out.WriteByte('}')
	default:
		out.Write(n.raw)
	}
}
