//go:build !mutant_m11

package textkit

import "math/big"

// pageCountInt is `-(-total // per_page)` on ints, per_page != 0.
func pageCountInt(total, perPage *big.Int) *big.Int {
	q := floorDivInt(new(big.Int).Neg(total), perPage)
	return q.Neg(q)
}
