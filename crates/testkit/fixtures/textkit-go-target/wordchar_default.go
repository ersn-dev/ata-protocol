//go:build !mutant_m03

package textkit

// isWordChar is the regex class `\w` on str patterns: `str.isalnum()` or `_`.
func isWordChar(r rune) bool { return isAlnum(r) || r == '_' }
