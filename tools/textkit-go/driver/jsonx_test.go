package driver

import "testing"

func TestCheckValue(t *testing.T) {
	cases := []struct {
		text  string
		valid bool
	}{
		{`[null,true,"s",9007199254740991,-9007199254740991]`, true},
		{`9007199254740992`, false},
		{`-0`, false},
		{`1.0`, false},
		{`{"$int":"-12345678901234567890"}`, true},
		{`{"$int":"012"}`, false},
		{`{"$float":1e3}`, true},
		{`{"$float":"NaN","native":"f64"}`, true},
		{`{"$float":-0.0}`, false},
		{`{"$float":1e400}`, false},
		{`{"$bytes":"aGk="}`, true},
		{`{"$bytes":"aGl="}`, false},
		{`{"$bytes":"aGk"}`, false},
		{`{"$map":[[1,2],[{"$int":"1"},3]]}`, false},
		{`{"$map":[["a",1],[{"$string":"a","native":"str"},3]]}`, false},
		{`{"$map":[[{"$float":1},1],[{"$float":1.0},2]]}`, false},
		{`{"$map":[["a",1],["b",2]]}`, true},
		{`{"$map":[["a"]]}`, false},
		{`{"$x-rust-anything-undefined":true}`, true},
		{`{"$x-Bad":true}`, false},
		{`{"$decimal":"1"}`, false},
		{`{"a":1}`, false},
		{`"\ud800"`, false},
		{`"\ud83d\ude00"`, true},
	}
	for _, c := range cases {
		n, err := parseJSON([]byte(c.text))
		if err != nil {
			t.Fatalf("%s: %v", c.text, err)
		}
		if err := checkValue(n); (err == nil) != c.valid {
			t.Errorf("%s: valid=%v, error %v", c.text, c.valid, err)
		}
	}
}

func TestParseRejects(t *testing.T) {
	for _, text := range []string{`{"a":1,"a":2}`, `NaN`, `01`, `1.`, `"a` + "\x01" + `"`, `[1,]`, `{} {}`, "\"\xff\""} {
		if _, err := parseJSON([]byte(text)); err == nil {
			t.Errorf("accepted %q", text)
		}
	}
}
