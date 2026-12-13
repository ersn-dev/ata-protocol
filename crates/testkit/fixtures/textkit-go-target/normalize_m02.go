//go:build mutant_m02

package textkit

import "golang.org/x/text/unicode/norm"

// M02: canonical (NFC) instead of compatibility decomposition (NFKD).
func slugNormalize(s string) string { return norm.NFC.String(s) }
