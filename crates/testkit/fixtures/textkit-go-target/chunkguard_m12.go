//go:build mutant_m12

package textkit

// M12: returns no chunks instead of raising ValueError.
func nonPositiveSize() (any, *pyErr) { return pyList{}, nil }
