//go:build !mutant_m02

package textkit

import "golang.org/x/text/unicode/norm"

// slugNormalize is `unicodedata.normalize("NFKD", text)`.
func slugNormalize(s string) string { return norm.NFKD.String(s) }
