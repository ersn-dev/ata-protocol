//go:build !mutant_m01

package textkit

import (
	"strings"

	"golang.org/x/text/unicode/norm"
)

// dropCombining keeps the characters with `unicodedata.combining(c) == 0`.
func dropCombining(s string) string {
	var b strings.Builder
	for i := 0; i < len(s); {
		p := norm.NFKD.PropertiesString(s[i:])
		size := max(p.Size(), 1)
		if p.CCC() == 0 {
			b.WriteString(s[i : i+size])
		}
		i += size
	}
	return b.String()
}
