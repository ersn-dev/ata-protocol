//go:build mutant_m05

package textkit

import (
	"math/big"
	"unicode/utf8"
)

// M05: `slug[:end]` counted in UTF-8 bytes, backing off to a character boundary.
func clipRunes(s string, end *big.Int) string {
	e := sliceEnd(len(s), end)
	for e > 0 && e < len(s) && !utf8.RuneStart(s[e]) {
		e--
	}
	return s[:e]
}
