//go:build mutant_m06

package textkit

import "math/big"

// M06: a negative max_length clips to nothing instead of counting from the end.
func sliceEnd(n int, end *big.Int) int {
	if end.Sign() < 0 {
		return 0
	}
	return clampIndex(n, end)
}
