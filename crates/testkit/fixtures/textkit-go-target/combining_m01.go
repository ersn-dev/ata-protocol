//go:build mutant_m01

package textkit

// M01: combining marks are kept, so they split words instead of vanishing.
func dropCombining(s string) string { return s }
