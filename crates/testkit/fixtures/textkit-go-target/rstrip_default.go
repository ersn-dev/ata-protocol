//go:build !mutant_m07

package textkit

import "strings"

// rstripSep is `slug.rstrip(sep)`: drop trailing characters that occur anywhere in sep.
func rstripSep(s, sep string) string {
	return strings.TrimRightFunc(s, func(r rune) bool { return strings.ContainsRune(sep, r) })
}
