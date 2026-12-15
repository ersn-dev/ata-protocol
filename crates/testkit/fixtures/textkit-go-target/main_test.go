//go:build !mutant_m01 && !mutant_m02 && !mutant_m03 && !mutant_m04 && !mutant_m05 && !mutant_m06 && !mutant_m07 && !mutant_m08 && !mutant_m09 && !mutant_m10 && !mutant_m11 && !mutant_m12 && !mutant_wrong_err_kind

package textkit

import (
	"strings"
	"testing"
)

// evalOutcome evaluates a request and reduces it to what the baseline compares: the ok value,
// the exception class, or "failure".
func evalOutcome(t *testing.T, request string) string {
	t.Helper()
	reply, perr := eval([]byte(request))
	v, err := parseJSON([]byte(reply))
	if err != nil {
		t.Fatalf("reply is not JSON: %v: %s", err, reply)
	}
	o := v.(*jsonObj)
	if ok, present := o.get("ok"); present {
		return jsonText(obj("ok", ok))
	}
	if e, present := o.get("error"); present {
		if perr == nil {
			t.Fatalf("error reply without pyErr: %s", reply)
		}
		if _, hasLabel := e.(*jsonObj).get("label"); hasLabel {
			t.Fatalf("error reply unexpectedly contains label: %s", reply)
		}
		return perr.label
	}
	if _, present := o.get("failure"); present {
		return "failure"
	}
	t.Fatalf("reply has no outcome: %s", reply)
	return ""
}

// Expected outcomes are what the Python original gives through the python-function driver.
func TestPythonSemantics(t *testing.T) {
	cases := []struct{ request, want string }{
		// slugify: NFKD, combining marks, \w by category, final sigma, code-point slices.
		{`{"fn":"slugify","args":["ΟΔΟΣ ΣΑΣ"],"kwargs":{"$map":[]}}`, `{"ok":"οδος-σας"}`},
		{`{"fn":"slugify","args":["Ünïcödé ﬁ ² Ⅻ x_y"],"kwargs":{"$map":[]}}`, `{"ok":"unicode-fi-2-xii-x_y"}`},
		{`{"fn":"slugify","args":["hello world"],"kwargs":{"$map":[["max_length",-3]]}}`, `{"ok":"hello-wo"}`},
		{`{"fn":"slugify","args":["a b c","-+"],"kwargs":{"$map":[["max_length",4]]}}`, `{"ok":"a-+b"}`},
		{`{"fn":"slugify","args":["ab",{"$x-rust-anything-undefined":true}],"kwargs":{"$map":[["max_length",{"$int":"-100000000000000000000"}]]}}`, `{"ok":""}`},
		{`{"fn":"slugify","args":["",{"$bytes":"LQ=="}],"kwargs":{"$map":[["max_length",true]]}}`, `{"ok":{"$bytes":""}}`},
		{`{"fn":"slugify","args":[5],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"slugify","args":[{"$float":1.5}],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"slugify","args":["a",5],"kwargs":{"$map":[]}}`, `AttributeError`},
		{`{"fn":"slugify","args":["a"],"kwargs":{"$map":[["max_length",{"$float":1.5}]]}}`, `TypeError`},
		// Binding like a CPython call.
		{`{"fn":"slugify","args":["a"],"kwargs":{"$map":[["foo",1]]}}`, `TypeError`},
		{`{"fn":"slugify","args":[],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"slugify","args":["a","b","c"],"kwargs":{"$map":[]}}`, `TypeError`},
		// call_args: trailing omitted arguments use defaults, other omitted ones become None.
		{`{"fn":"slugify","args":["ab",{"$x-rust-anything-undefined":true}],"kwargs":{"$map":[]}}`, `{"ok":"ab"}`},
		{`{"fn":"slugify","args":["ab"],"kwargs":{"$map":[["max_length",{"$x-rust-anything-undefined":true}]]}}`, `{"ok":"ab"}`},
		{`{"fn":"word_counts","args":[{"$x-rust-anything-undefined":true},1],"kwargs":{"$map":[]}}`, `AttributeError`},
		{`{"fn":"chunk","args":[[1],{"$x-rust-anything-undefined":true}],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"slugify","args":[[{"$x-rust-anything-undefined":true}]],"kwargs":{"$map":[]}}`, `failure`},
		// word_counts: str.split() whitespace includes U+001C; bool and float thresholds.
		{`{"fn":"word_counts","args":["a\u001cb A. (a)",true],"kwargs":{"$map":[]}}`, `{"ok":{"$map":[["a",3],["b",1]]}}`},
		{`{"fn":"word_counts","args":["Hello hello ΣΑΣ",{"$float":2.5}],"kwargs":{"$map":[]}}`, `{"ok":{"$map":[["hello",2],["σας",1]]}}`},
		{`{"fn":"word_counts","args":["a","x"],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"word_counts","args":[{"$bytes":"YSBi"}],"kwargs":{"$map":[]}}`, `TypeError`},
		// chunk: any sliceable sequence, Python's check order, big sizes.
		{`{"fn":"chunk","args":[{"$x-rust-anything-tuple":[1,2,3]},2],"kwargs":{"$map":[]}}`, `{"ok":[{"$x-rust-anything-tuple":[1,2]},{"$x-rust-anything-tuple":[3]}]}`},
		{`{"fn":"chunk","args":["abcde",2],"kwargs":{"$map":[]}}`, `{"ok":["ab","cd","e"]}`},
		{`{"fn":"chunk","args":[[1],{"$float":0.5}],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"chunk","args":[{"$map":[["a",1]]},1],"kwargs":{"$map":[]}}`, `KeyError`},
		{`{"fn":"chunk","args":[[],-1],"kwargs":{"$map":[]}}`, `ValueError`},
		{`{"fn":"chunk","args":[[1,2],{"$int":"1000000000000000000000000000000"}],"kwargs":{"$map":[]}}`, `{"ok":[[1,2]]}`},
		{`{"fn":"chunk","args":[{"$x-rust-anything-tuple":[{"$x-rust-anything-float":"0x1.0000000000000p+60"},3]},1],"kwargs":{"$map":[]}}`, `{"ok":[{"$x-rust-anything-tuple":[{"$x-rust-anything-float":"0x1.0000000000000p+60"}]},{"$x-rust-anything-tuple":[3]}]}`},
		// page_count: floor division, unbounded ints, floats, bools.
		{`{"fn":"page_count","args":[{"$int":"9223372036854775807"},255],"kwargs":{"$map":[]}}`, `{"ok":{"$int":"36170086419038337"}}`},
		{`{"fn":"page_count","args":[{"$int":"-9223372036854775808"},-1],"kwargs":{"$map":[]}}`, `{"ok":{"$int":"9223372036854775808"}}`},
		{`{"fn":"page_count","args":[-7,2],"kwargs":{"$map":[]}}`, `{"ok":-3}`},
		{`{"fn":"page_count","args":[7,-2],"kwargs":{"$map":[]}}`, `{"ok":-3}`},
		{`{"fn":"page_count","args":[{"$float":7.5},2],"kwargs":{"$map":[]}}`, `{"ok":{"$float":4}}`},
		{`{"fn":"page_count","args":[1,0],"kwargs":{"$map":[]}}`, `ZeroDivisionError`},
		{`{"fn":"page_count","args":[true,true],"kwargs":{"$map":[]}}`, `{"ok":1}`},
		{`{"fn":"page_count","args":["a",1],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"page_count","args":[{"$int":"1` + strings.Repeat("0", 400) + `"},{"$float":2.0}],"kwargs":{"$map":[]}}`, `OverflowError`},
		// mean: compensated float sum (bools and ints join it), correctly rounded int division.
		{`{"fn":"mean","args":[[` + strings.Repeat(`{"$float":0.1},`, 9) + `{"$float":0.1}]],"kwargs":{"$map":[]}}`, `{"ok":{"$float":0.1}}`},
		{`{"fn":"mean","args":[[{"$float":1e+16},true,{"$float":1.0},{"$float":-1e+16}]],"kwargs":{"$map":[]}}`, `{"ok":{"$float":0.5}}`},
		{`{"fn":"mean","args":[[{"$int":"1000000000000000000000000000000"},1]],"kwargs":{"$map":[]}}`, `{"ok":{"$float":5e+29}}`},
		{`{"fn":"mean","args":[[{"$int":"1` + strings.Repeat("0", 400) + `"}]],"kwargs":{"$map":[]}}`, `OverflowError`},
		{`{"fn":"mean","args":[[]],"kwargs":{"$map":[]}}`, `ZeroDivisionError`},
		{`{"fn":"mean","args":["ab"],"kwargs":{"$map":[]}}`, `TypeError`},
		{`{"fn":"mean","args":[[{"$float":1e+21}]],"kwargs":{"$map":[]}}`, `{"ok":{"$float":1e+21}}`},
		{`{"fn":"mean","args":[[{"$float":1e-07}]],"kwargs":{"$map":[]}}`, `{"ok":{"$float":1e-7}}`},
		// Inputs the driver cannot decode are failures, not observations.
		{`{"fn":"slugify","args":[1152921504606846976],"kwargs":{"$map":[]}}`, `failure`},
		{`{"fn":"slugify","args":[{"$map":[[1,1],[true,2]]}],"kwargs":{"$map":[]}}`, `failure`},
		{`{"fn":"chunk","args":[{"$x-rust-anything-tuple":[{"$float":1.152921504606847e+18}]},1],"kwargs":{"$map":[]}}`, `failure`},
		{`{"fn":"slugify","args":["\ud800"],"kwargs":{"$map":[]}}`, `failure`},
		{`{"fn":"nope","args":[],"kwargs":{"$map":[]}}`, `failure`},
	}
	for _, c := range cases {
		if got := evalOutcome(t, c.request); got != c.want {
			t.Errorf("%s\n got %s\nwant %s", c.request, got, c.want)
		}
	}
}

// The driver records the arguments as the program left them, omitted markers included.
func TestArgsAfterEchoesInput(t *testing.T) {
	reply := string(Call([]byte(`{"fn":"slugify","args":["x",{"$x-rust-anything-undefined":true}],"kwargs":{"$map":[["max_length",{"$int":"5"}]]}}`)))
	want := `{"ok":"x","args_after":["x",{"$x-rust-anything-undefined":true}],"kwargs_after":{"$map":[["max_length",5]]},"stdout":""}`
	if reply != want {
		t.Errorf("got  %s\nwant %s", reply, want)
	}
}

func TestErrorKindsEmitted(t *testing.T) {
	cases := []struct{ request, wantKind string }{
		{`{"fn":"chunk","args":[[],-1],"kwargs":{"$map":[]}}`, "x-value-error"},
		{`{"fn":"slugify","args":[5],"kwargs":{"$map":[]}}`, "x-type-error"},
		{`{"fn":"slugify","args":["a",5],"kwargs":{"$map":[]}}`, "x-attribute-error"},
		{`{"fn":"chunk","args":[{"$map":[["a",1]]},1],"kwargs":{"$map":[]}}`, "x-key-error"},
		{`{"fn":"page_count","args":[1,0],"kwargs":{"$map":[]}}`, "x-zero-division"},
		{`{"fn":"mean","args":[[{"$int":"1` + strings.Repeat("0", 400) + `"}]],"kwargs":{"$map":[]}}`, "x-overflow"},
	}
	for _, c := range cases {
		v, err := parseJSON(Call([]byte(c.request)))
		if err != nil {
			t.Fatalf("%s: %v", c.request, err)
		}
		e, ok := v.(*jsonObj).get("error")
		if !ok {
			t.Fatalf("%s: expected error reply", c.request)
		}
		got, _ := e.(*jsonObj).get("kind")
		if got != c.wantKind {
			t.Errorf("%s: kind = %v, want %q", c.request, got, c.wantKind)
		}
	}
}
