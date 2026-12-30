# Call replay for Java, C# and Kotlin

Use a workload that reaches the function and compiles the source in its checkout. Run one of these commands from the corresponding example project with its files tracked in Git.

```sh
fast scan --calls --focus Main.java::uniqueCount --workload catalog
fast scan --calls --focus Main.cs::UniqueCount --workload catalog
fast scan --calls --focus src/main/kotlin/demo/Fuzzy.kt::findDuplicates --workload dedupe
```

The probe runs inside a temporary copy. It snapshots the arguments, re-enters the selected function with the original objects, then records elapsed time, the result and the arguments after the call. A guard keeps recursive and concurrent entries out of that sample. The elapsed time includes child calls. Workload measurements use a clean copy.

At the first call in a replay run, the probe reads each compact JSON argument array, checks its types, invokes the function and writes its result and final arguments. The process exits after those calls. A thrown exception or malformed input fails replay. The verifier also checks the original workload, which is essential for observing behavior outside this function.

## Supported declarations

| Source           | Location                                                                            | Parameter and return types                                                                                |
| ---------------- | ----------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- |
| Java `.java`     | Static class methods with a block body                                              | `int`, `long`, `boolean`, `String`, `int[]`, `long[]`, `String[]`                                         |
| C# `.cs`         | Static class methods and top-level static functions with a block or expression body | `int`, `long`, `uint`, `ulong`, `bool`, `string` and arrays of those integer and string types             |
| Kotlin/JVM `.kt` | Top-level functions with block bodies or explicitly typed single-line expressions   | `Int`, `Long`, `Boolean`, `String`, `IntArray`, `LongArray`, `Array<String>`, `List<Int>`, `List<String>` |

Java and C# `void` and Kotlin `Unit` return JSON `null`. Kotlin also supports `List<List<Int>>` results and literal integer or Boolean defaults. The probes rely on the standard JDK, Kotlin/JVM standard library or .NET with `System.Text.Json`. No application dependency is added.

Select a unique name in a file. The scanner conservatively skips ambiguous names, entry points and unsupported signatures. Examples include C# `ref` and `out`, Kotlin extensions and suspend functions, scripts, conditional compilation in C#, and Java sources containing Unicode escapes. A prebuilt binary that ignores the edited source cannot produce a capture.

## Java methods of a class

Java also replays instance methods, and static methods whose parameters or result are the program's own classes, records and enums, lists, sets, maps and arrays of them, `double` and the boxed numbers. The receiver is recorded as the first argument with its private fields, and its state after the call is compared too.

```java
final class Shop {
    private final List<Order> orders;

    Report duplicates(double minimum) { ... }
}
```

```sh
fast scan --calls --focus Main.java::duplicates -- java Main.java
```

A record is built through its constructor. Any other class is created without running a constructor and filled field by field. The probe leaves out generic classes and methods, inner classes that need their outer object, interfaces, annotated parameters, varargs, `synchronized` and abstract methods, and types that are not data, such as `Object`, lambdas, streams, `Optional` and files. A value whose class differs from its declared type, or an object reachable twice in one call, is not recorded.

## Kotlin methods of a class

Kotlin also replays the methods of a class, and top-level functions whose parameters or result are the program's own classes, data classes and enums, lists, sets, maps and arrays of them, `Double`, `Char` and nullable values. The object the method runs on is recorded as the first argument with its private properties, and its state after the call is compared too.

```kotlin
class Shop(private val orders: List<Order>) {
    private var calls = 0

    fun duplicates(minimum: Double): Report { ... }
}
```

```sh
fast scan --calls --focus src/main/kotlin/Main.kt::duplicates -- gradle run -q
```

A class is created without running a constructor and filled property by property. The probe leaves out generic classes and functions, classes inside another class, interfaces, `object` and companion members, extension, `suspend`, `inline` and `internal` functions, annotated functions, `vararg`, expression bodies, and types that are not data, such as `Any`, function types, sequences, `Pair` and files. A value whose class is not the declared one, or one object reached twice in the arguments, is not recorded.

## Limits

The recorder attempts up to 64 calls and stores up to 16 successful samples within 8 MiB. Inputs must fit in 2 MiB of encoded JSON. Arrays and lists must have at most 300,000 elements. The recorder skips null inputs, repeated references to the same array or list across parameters and integers outside the safe JSON range of ±9,007,199,254,740,991. Wider output integers become decimal strings, including inside arrays.

Use deterministic functions whose relevant state is in their arguments. The probe does not preserve object identity, concrete list implementations, external writes, thread scheduling or other process state. If that distinction matters, choose a dedicated replay driver or use whole-workload verification. Captured values may contain sensitive application data. Treat the local session files accordingly.
