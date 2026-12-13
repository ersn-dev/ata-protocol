package textkit

import (
	"math/big"
	"strings"
)

// The target implementation of textkit's `words.py`. Each function takes the bound Python arguments and fails
// where the original raises, with the same exception class. Helpers named in the package doc
// live in their own files so a build tag can swap one for a planted mistake.

// slugify: `def slugify(text, sep="-", *, max_length=None)`.
func slugify(text, sep, maxLength any) (any, *pyErr) {
	s, ok := text.(string)
	if !ok {
		return nil, raise("TypeError", "normalize() argument 2 must be str, not %s", typeName(text))
	}
	kept := dropCombining(slugNormalize(s))
	// `re.split(r"[^\w]+", ...)`, keeping the non-empty words.
	words := strings.FieldsFunc(slugLower(kept), func(r rune) bool { return !isWordChar(r) })
	var slug string
	switch sp := sep.(type) {
	case string:
		slug = strings.Join(words, sp)
	case pyBytes:
		// `b"...".join(words)`: fine only when there is nothing to join.
		if len(words) > 0 {
			return nil, raise("TypeError", "sequence item 0: expected a bytes-like object, str found")
		}
		if maxLength != nil {
			if _, err := sliceIndex(maxLength); err != nil {
				return nil, err
			}
		}
		return pyBytes{}, nil
	default:
		return nil, raise("AttributeError", "'%s' object has no attribute 'join'", typeName(sep))
	}
	if maxLength == nil {
		return slug, nil
	}
	end, err := sliceIndex(maxLength)
	if err != nil {
		return nil, err
	}
	return rstripSep(clipRunes(slug, end), sep.(string)), nil
}

const wordPunctuation = ".,;:!?\"'()"

// wordCounts: `def word_counts(text, min_length=1)`.
func wordCounts(text, minLength any) (any, *pyErr) {
	var words []string
	switch t := text.(type) {
	case string:
		words = pySplit(t)
	case pyBytes:
		// `bytes.strip(str)` fails on the first word.
		if len(bytesSplit(t)) > 0 {
			return nil, raise("TypeError", "a bytes-like object is required, not 'str'")
		}
		return &pyDict{}, nil
	default:
		return nil, raise("AttributeError", "'%s' object has no attribute 'split'", typeName(text))
	}
	var order []string
	counts := map[string]int64{}
	for _, w := range words {
		w = pyLower(strings.Trim(w, wordPunctuation))
		long, err := compare(">=", big.NewInt(int64(wordLen(w))), minLength)
		if err != nil {
			return nil, err
		}
		if long {
			if _, seen := counts[w]; !seen {
				order = append(order, w)
			}
			counts[w]++
		}
	}
	out := &pyDict{}
	for _, w := range order {
		out.keys = append(out.keys, w)
		out.vals = append(out.vals, big.NewInt(counts[w]))
	}
	return out, nil
}

// chunk: `def chunk(items, size)`.
func chunk(items, size any) (any, *pyErr) {
	nonPositive, err := compare("<=", size, big.NewInt(0))
	if err != nil {
		return nil, err
	}
	if nonPositive {
		return nonPositiveSize()
	}
	// `range(0, len(items), size)`: len first, then the step must be an int.
	n, err := length(items)
	if err != nil {
		return nil, err
	}
	step, ok := asInt(size)
	if !ok {
		return nil, raise("TypeError", "'%s' object cannot be interpreted as an integer", typeName(size))
	}
	out := pyList{}
	if n == 0 {
		return out, nil
	}
	if _, isDict := items.(*pyDict); isDict {
		return nil, raise("KeyError", "slice(0, %s, None)", step)
	}
	st := n
	if step.IsInt64() && step.Int64() < int64(n) {
		st = int(step.Int64())
	}
	for i := 0; i < n; i += st {
		part, err := sliceSeq(items, i, min(i+st, n))
		if err != nil {
			return nil, err
		}
		out = append(out, part)
	}
	return out, nil
}

// pageCount: `def page_count(total, per_page): return -(-total // per_page)`.
func pageCount(total, perPage any) (any, *pyErr) {
	t, tInt := asInt(total)
	p, pInt := asInt(perPage)
	if tInt && pInt {
		if p.Sign() == 0 {
			return nil, raise("ZeroDivisionError", "division by zero")
		}
		return pageCountInt(t, p), nil
	}
	negated, err := neg(total)
	if err != nil {
		return nil, err
	}
	q, err := floorDiv(negated, perPage)
	if err != nil {
		return nil, err
	}
	return neg(q)
}

// mean: `def mean(values): return sum(values) / len(values)`.
func mean(values any) (any, *pyErr) {
	items, err := iterate(values)
	if err != nil {
		return nil, err
	}
	total, err := pySum(items)
	if err != nil {
		return nil, err
	}
	return trueDivLen(total, len(items))
}
