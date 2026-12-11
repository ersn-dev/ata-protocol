//go:build !mutant_m12

package main

// nonPositiveSize is what chunk does for size <= 0.
func nonPositiveSize() (any, *pyErr) { return nil, raise("ValueError", "size must be positive") }
