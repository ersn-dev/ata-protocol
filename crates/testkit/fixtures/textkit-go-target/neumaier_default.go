//go:build !mutant_m09

package textkit

import "math"

// neumaierStep adds x to a compensated float sum, as CPython `sum()` does.
func neumaierStep(total, c, x float64) (float64, float64) {
	t := total + x
	if math.Abs(total) >= math.Abs(x) {
		c += (total - t) + x
	} else {
		c += (x - t) + total
	}
	return t, c
}
