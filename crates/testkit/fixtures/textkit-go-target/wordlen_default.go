//go:build !mutant_m08

package textkit

import "unicode/utf8"

// wordLen is `len(word)`, in code points.
func wordLen(w string) int { return utf8.RuneCountInString(w) }
