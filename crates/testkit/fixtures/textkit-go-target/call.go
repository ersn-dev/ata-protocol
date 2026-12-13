package textkit

import (
	"fmt"
	"math/big"
	"strings"
)

// param is one parameter of a migrated function's Python signature.
type param struct {
	name   string
	kwOnly bool
	hasDef bool
	def    any
}

type function struct {
	params []param
	call   func(args []any) (any, *pyErr)
}

// functions are the exports of `textkit.words` the target provides, with their signatures.
var functions = map[string]function{
	"slugify": {
		[]param{{name: "text"}, {name: "sep", hasDef: true, def: "-"}, {name: "max_length", kwOnly: true, hasDef: true}},
		func(a []any) (any, *pyErr) { return slugify(a[0], a[1], a[2]) },
	},
	"word_counts": {
		[]param{{name: "text"}, {name: "min_length", hasDef: true, def: big.NewInt(1)}},
		func(a []any) (any, *pyErr) { return wordCounts(a[0], a[1]) },
	},
	"chunk": {
		[]param{{name: "items"}, {name: "size"}},
		func(a []any) (any, *pyErr) { return chunk(a[0], a[1]) },
	},
	"page_count": {
		[]param{{name: "total"}, {name: "per_page"}},
		func(a []any) (any, *pyErr) { return pageCount(a[0], a[1]) },
	},
	"mean": {
		[]param{{name: "values"}},
		func(a []any) (any, *pyErr) { return mean(a[0]) },
	},
}

// requiredCount is how many leading positional parameters have no default.
func (f function) requiredCount() int {
	n := 0
	for _, p := range f.params {
		if p.kwOnly || p.hasDef {
			break
		}
		n++
	}
	return n
}

func (f function) positionalCount() int {
	n := 0
	for _, p := range f.params {
		if !p.kwOnly {
			n++
		}
	}
	return n
}

// callArgs is the rust-anything codec's `call_args`: trailing omitted arguments beyond the
// required positional parameters are dropped so defaults apply; any other omitted argument or
// keyword becomes None. An omitted value nested inside an argument cannot be passed at all.
func callArgs(f function, args []any, kwargs *pyDict) ([]any, *pyDict, error) {
	keep := f.requiredCount()
	for len(args) > keep && args[len(args)-1] == undefinedArg {
		args = args[:len(args)-1]
	}
	for _, v := range append(append([]any{}, args...), kwargs.vals...) {
		if v != undefinedArg {
			if err := rejectNested(v); err != nil {
				return nil, nil, err
			}
		}
	}
	pass := make([]any, len(args))
	for i, a := range args {
		if a != undefinedArg {
			pass[i] = a
		}
	}
	kw := &pyDict{keys: kwargs.keys, vals: make([]any, len(kwargs.vals))}
	for i, v := range kwargs.vals {
		if v != undefinedArg {
			kw.vals[i] = v
		}
	}
	return pass, kw, nil
}

func rejectNested(v any) error {
	var items []any
	switch x := v.(type) {
	case undefinedT:
		return unrep("%s inside an argument", undefinedTag)
	case pyList:
		items = x
	case pyTuple:
		items = x
	case pySet:
		items = x
	case *pyDict:
		items = append(append([]any{}, x.keys...), x.vals...)
	}
	for _, item := range items {
		if err := rejectNested(item); err != nil {
			return err
		}
	}
	return nil
}

// bind assigns arguments to parameters the way CPython does, raising its TypeErrors.
func bind(name string, f function, args []any, kwargs *pyDict) ([]any, *pyErr) {
	bound := make([]any, len(f.params))
	set := make([]bool, len(f.params))
	npos := f.positionalCount()
	for i := 0; i < len(args) && i < npos; i++ {
		bound[i], set[i] = args[i], true
	}
	kwOnlyGiven := 0
	for i, k := range kwargs.keys {
		key := k.(string)
		at := -1
		for j, p := range f.params {
			if p.name == key {
				at = j
			}
		}
		if at < 0 {
			return nil, raise("TypeError", "%s() got an unexpected keyword argument '%s'", name, key)
		}
		if set[at] {
			return nil, raise("TypeError", "%s() got multiple values for argument '%s'", name, key)
		}
		if f.params[at].kwOnly {
			kwOnlyGiven++
		}
		bound[at], set[at] = kwargs.vals[i], true
	}
	if len(args) > npos {
		takes := fmt.Sprint(npos)
		if req := f.requiredCount(); req < npos {
			takes = fmt.Sprintf("from %d to %d", req, npos)
		}
		given := fmt.Sprintf("%d %s", len(args), plural(len(args), "was", "were"))
		if kwOnlyGiven > 0 {
			given = fmt.Sprintf("%d positional %s (and %d keyword-only %s) were given", len(args),
				plural(len(args), "argument", "arguments"), kwOnlyGiven, plural(kwOnlyGiven, "argument", "arguments"))
		} else {
			given += " given"
		}
		return nil, raise("TypeError", "%s() takes %s positional %s but %s", name, takes,
			plural(npos, "argument", "arguments"), given)
	}
	var missing []string
	for i, p := range f.params {
		if !set[i] {
			if !p.hasDef {
				missing = append(missing, "'"+p.name+"'")
			}
			bound[i] = p.def
		}
	}
	if len(missing) > 0 {
		list := missing[0]
		switch n := len(missing); {
		case n == 2:
			list = missing[0] + " and " + missing[1]
		case n > 2:
			list = strings.Join(missing[:n-1], ", ") + ", and " + missing[n-1]
		}
		return nil, raise("TypeError", "%s() missing %d required positional %s: %s", name, len(missing),
			plural(len(missing), "argument", "arguments"), list)
	}
	return bound, nil
}

func plural(n int, one, many string) string {
	if n == 1 {
		return one
	}
	return many
}
