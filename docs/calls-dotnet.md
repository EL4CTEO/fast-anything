# Call replay for VB.NET and F#

Select a function in a tracked file and run the project's normal .NET command. For example, a VB.NET application with a module function named `Count` in `Program.vb` can use the following command.

```sh
fast scan --calls --focus Program.vb::Count -- dotnet run -c Release
```

The same command works for an F# application after changing the focus to its file and binding, such as `Program.fs::count`. A script can use `-- dotnet fsi Program.fsx`. The command must compile or interpret the edited copy and reach the selected function. Use a .NET runtime that provides `System.Text.Json`.

## Supported functions

VB.NET accepts synchronous module functions and subs, and `Shared` members of a class. Use a single-line header, ordinary names and explicit types. Both `ids() As Integer` and `ids As Integer()` work. Supported types are `Integer`, `Long`, `String`, `Boolean`, and one-dimensional integer and string arrays.

```vb
Public Function Count(ids As Integer(), limit As Integer) As Integer
    Dim total As Integer = 0
    For Each id As Integer In ids
        If id < limit Then total += 1
    Next
    Return total
End Function
```

F# accepts top-level `let` and `let rec` bindings with typed, parenthesized parameters and a single-line header. Curried and tupled arguments work. The probe supports `int`, `int32`, `int64`, `string`, `bool`, and one-dimensional integer and string arrays. It accepts both `int[]` and `int array`. The result type can be inferred.

```fsharp
let count (ids: int array) (limit: int) =
    ids |> Array.filter (fun id -> id < limit) |> Array.length
```

The adapters skip ambiguous names, entry points, conditional compilation, multiline strings, VB.NET `ByRef` parameters and F# destructuring or mutual recursion. Prefer a deterministic function whose result and changes to its arguments capture the behavior being tested. The probe may re-enter the function, so timing includes any calls it makes.

## Data and limits

Each successful recording includes the original arguments, elapsed nanoseconds, result, and post-call arguments. Subroutines and F# `unit` return JSON `null`. The first entry in a replay process invokes the function for each input and then exits. Invalid input, a thrown exception or an unsupported result prevents successful replay.

The recorder tries up to 64 calls and stores up to 16 successful samples within 8 MiB. Inputs must fit in 2 MiB of JSON. Arrays must have at most 300,000 elements. The recorder skips null inputs, aliased arrays and integers outside ±9,007,199,254,740,991. Wider output integers become decimal strings. The session can contain source data from your application.

For C# see [Call replay for Java, C# and Kotlin](calls-managed.md).
