//go:build mutant_wrong_err_kind

package textkit

// Wrong error kind mutant: raises TypeError instead of ValueError for chunk(items, size <= 0).
func nonPositiveSize() (any, *pyErr) { return nil, raise("TypeError", "size must be positive") }
