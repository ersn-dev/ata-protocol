//go:build mutant_m11

package textkit

import (
	"math"
	"math/big"
)

// M11: ceiling division through float64, which loses precision beyond 2^53.
func pageCountInt(total, perPage *big.Int) *big.Int {
	t, _ := new(big.Float).SetInt(total).Float64()
	p, _ := new(big.Float).SetInt(perPage).Float64()
	n, _ := big.NewFloat(math.Ceil(t / p)).Int(nil)
	return n
}
