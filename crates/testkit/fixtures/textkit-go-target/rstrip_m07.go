//go:build mutant_m07

package textkit

import "strings"

// M07: removes one trailing copy of sep instead of every trailing character of sep.
func rstripSep(s, sep string) string { return strings.TrimSuffix(s, sep) }
