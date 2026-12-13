//go:build mutant_m09

package textkit

import "math"

// M09 (equivalent): `>` instead of `>=`. With |total| == |x| both branches compute the same
// value (total == x makes them the same expression, total == -x makes both zero).
func neumaierStep(total, c, x float64) (float64, float64) {
	t := total + x
	if math.Abs(total) > math.Abs(x) {
		c += (total - t) + x
	} else {
		c += (x - t) + total
	}
	return t, c
}
