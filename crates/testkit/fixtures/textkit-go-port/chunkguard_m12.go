//go:build mutant_m12

package main

// M12: returns no chunks instead of raising ValueError.
func nonPositiveSize() (any, *pyErr) { return pyList{}, nil }
