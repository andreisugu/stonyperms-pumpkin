module github.com/andreisugu/stonyperms-pumpkin/interop

go 1.26.9

// The checker links against the Go reference implementation in a sibling checkout, not a
// published version, so it always tests Gate's current code and never a stale tag.
require github.com/andreisugu/stonyperms-gate v0.0.0

replace github.com/andreisugu/stonyperms-gate => ../stonyperms-gate
