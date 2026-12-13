//go:build !mutant_m10

package textkit

import "math/big"

// floorDivInt is Python int `a // b` for b != 0: the quotient rounds toward negative infinity.
func floorDivInt(a, b *big.Int) *big.Int {
	q, m := new(big.Int).QuoRem(a, b, new(big.Int))
	if m.Sign() != 0 && (m.Sign() < 0) != (b.Sign() < 0) {
		q.Sub(q, big.NewInt(1))
	}
	return q
}
