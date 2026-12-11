//go:build mutant_m08

package main

// M08: `len(word)` as Go len, in UTF-8 bytes.
func wordLen(w string) int { return len(w) }
