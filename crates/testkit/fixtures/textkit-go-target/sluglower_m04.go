//go:build mutant_m04

package textkit

import "strings"

// M04: strings.ToLower, which maps a word-final capital sigma to σ instead of ς.
func slugLower(s string) string { return strings.ToLower(s) }
