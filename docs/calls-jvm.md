# Replaying JVM assembly with Jasmin

The [stock example](../examples/v4-jvm/) calculates closing inventory from opening stock, receipts and shipments. Put Node, `java` and `javac` on `PATH`. Set `JASMIN_JAR` to the absolute path of the [Jasmin 3.0.3 jar with dependencies](https://repo.maven.apache.org/maven2/ca/mcgill/sable/jasmin/3.0.3/jasmin-3.0.3-jar-with-dependencies.jar).

```sh
cd examples/v4-jvm
fast scan --calls --focus Stock.j::afterShift
```

In each disposable copy, `build.mjs` assembles `Stock.j` and compiles the Java host. The trusted driver in `fast-replay.json` runs that host. It calls the static JVM method `Stock.afterShift(III)I` and reports the return value and unchanged inputs. Each replay line is a compact JSON array of three integer quantities from 0 to 999999.

## A total that hides three errors

The three shifts end with 117, 86 and 55 units. Receipts and shipments both total 31, so exchanging `iload_1` and `iload_2` still gives 258 units overall. The individual results change to 123, 64 and 71. Replay detects the first incorrect result before timing.

Run `node --test tests/v4-jvm.test.mjs` from the repository root after building Fast Anything to reproduce the check. The test skips when the JDK or jar path is unavailable.
