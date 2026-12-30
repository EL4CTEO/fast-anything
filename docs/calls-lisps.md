# Function replay for integer and list procedures

Use a trusted workload that calls an ordinary top-level procedure. The following examples assume a procedure named `total` in the corresponding script.

```sh
fast scan --calls --focus main.rkt::total -- racket main.rkt
fast scan --calls --focus main.scm::total -- scheme --script main.scm
fast scan --calls --focus main.lisp::total -- sbcl --script main.lisp
```

| Runtime     | Supported form                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------ |
| Racket      | `#lang racket` or `#lang racket/base` with `(define (total xs n) ...)`                                 |
| Chez Scheme | A plain script with `(define (total xs n) ...)` and the standard Chez bindings                         |
| SBCL        | `(defun total (xs n) ...)` in the default package. A leading docstring and declarations are preserved. |

Use fixed positional parameters and a single result. Input cases may contain exact integers in the range ±9,007,199,254,740,991 and proper lists of those numbers, including nested and empty lists. The replay parser reads decimal digits and JSON list delimiters directly. It never sends replay data through a Lisp reader or evaluator.

Recording saves each argument list before the call, the result and the caller-visible arguments afterward. Verification compares these values in separate disposable copies. For example, changing the first pair with `set-car!` in Chez Scheme or `(setf (car xs) ...)` in Common Lisp affects the observed arguments. Rebinding a local variable leaves the caller’s list unchanged. Wider integer results become decimal strings. In Common Lisp, `nil` represents the empty list.

The probes skip cyclic, shared or improper input lists, fractions, strings, vectors and custom objects. Discovery can decline a file containing reader extensions, macros, ambiguous declarations or unsupported language forms. Use a trusted `fast-replay.json` driver for custom representations or `--whole` for workload-only verification.

After `npm run build:ts`, run `node --test tests/v4-calls-lisps.test.mjs`. Tests skip a runtime when it is unavailable.
