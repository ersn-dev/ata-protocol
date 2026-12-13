//go:build mutant_m03

package textkit

// M03: `\w` as Go regexp has it, ASCII only.
func isWordChar(r rune) bool {
	return r == '_' || (r >= '0' && r <= '9') || (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z')
}
