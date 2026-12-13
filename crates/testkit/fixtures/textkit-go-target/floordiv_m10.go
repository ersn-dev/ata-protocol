//go:build mutant_m10

package textkit

import "math/big"

// M10: Go integer division, which truncates toward zero instead of flooring.
func floorDivInt(a, b *big.Int) *big.Int { return new(big.Int).Quo(a, b) }
