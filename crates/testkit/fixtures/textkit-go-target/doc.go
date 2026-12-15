// Package textkit is a Go target implementation of textkit's `words.py` (`slugify`, `word_counts`,
// `chunk`, `page_count`, `mean`) behind the call interface the textkit-go driver links against:
// Call takes one JSON request (`{"fn", "args", "kwargs"}`, ADR-015 values with rust-anything
// omitted-argument markers) and returns one JSON reply (`ok` or `error` with `args_after`,
// `kwargs_after` and `stdout`, or `failure`). `prepare` links it with the driver into one
// executable; the package never touches stdin or stdout.
//
// The target keeps the Python calling convention of the original: arguments bind like a CPython
// call, with the rust-anything `call_args` rule for omitted arguments; ints are unbounded
// (math/big); bool counts as int; and an argument of the wrong type fails with the exception
// class the original raises (TypeError, AttributeError, KeyError, ...), not a Go error.
// Unicode data comes from golang.org/x/text and the Go standard library; characters assigned
// in a Unicode version newer or older than the Python's can classify differently. A set is
// iterated in its value order, not CPython's hash order, which only `mean` of a float set
// could observe.
//
// # Planted wrong targets
//
// Building with the tag mutant_mNN swaps one helper for a realistic migration mistake. The
// default build is the faithful target. Each mutated helper lives in <helper>_default.go
// (`//go:build !mutant_mNN`) and <helper>_mNN.go.
//
//	ID   Function     Mistake                                                     Pools catch it
//	M01  slugify      combining marks kept after NFKD (combining_m01.go)          yes
//	M02  slugify      NFC instead of NFKD (normalize_m02.go)                      yes
//	M03  slugify      `\w` as Go regexp's ASCII class (wordchar_m03.go)           yes
//	M04  slugify      strings.ToLower: no final sigma (sluglower_m04.go)          yes
//	M05  slugify      max_length counted in UTF-8 bytes (clip_m05.go)             yes
//	M06  slugify      negative max_length clips to "" (sliceend_m06.go)           yes
//	M07  slugify      rstrip(sep) as TrimSuffix (rstrip_m07.go)                   yes
//	M08  word_counts  len(word) in UTF-8 bytes (wordlen_m08.go)                   yes
//	M09  mean         Neumaier branch `>` instead of `>=` (neumaier_m09.go)       no: equivalent
//	M10  page_count   int `//` truncates instead of flooring (floordiv_m10.go)     yes
//	M11  page_count   int math through float64, wrong past 2^53 (pagecount_m11.go) yes
//	M12  chunk        size <= 0 returns [] instead of raising (chunkguard_m12.go) yes
//	mutant_wrong_err_kind  chunk  size <= 0 raises TypeError instead of ValueError (chunkguard_wrong_err_kind.go)  yes
package textkit
