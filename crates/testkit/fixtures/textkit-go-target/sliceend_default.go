//go:build !mutant_m06

package textkit

import "math/big"

// sliceEnd resolves the stop bound of `seq[:end]` for a sequence of n items.
func sliceEnd(n int, end *big.Int) int { return clampIndex(n, end) }
