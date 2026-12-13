//go:build !mutant_m04

package textkit

// slugLower is `str.lower()` in slugify.
func slugLower(s string) string { return pyLower(s) }
