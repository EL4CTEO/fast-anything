# fast-anything's PowerShell loader: given a function and the library of its verified Rust port,
# returns the function that calls the port (or the function itself when the port can't be loaded).
# Called by the block fast enable adds after the function; not meant to be used by hand.
param($__fa_f, $__fa_lib)
try {
    . (Join-Path $PSScriptRoot 'types.ps1')
    $__fa_n = [FastAnything.Port]::Load((Join-Path $PSScriptRoot $__fa_lib), $__fa_f)
    if ($__fa_n -lt 0) { return $__fa_f }
    [scriptblock]::Create([FastAnything.Shim]::Build($__fa_f, 'port', $__fa_n))
} catch {
    $__fa_f
}
