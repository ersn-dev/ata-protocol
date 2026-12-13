//go:build !mutant_m05

package textkit

import "math/big"

// clipRunes is `slug[:end]`, counted in code points.
func clipRunes(s string, end *big.Int) string {
	runes := []rune(s)
	return string(runes[:sliceEnd(len(runes), end)])
}
