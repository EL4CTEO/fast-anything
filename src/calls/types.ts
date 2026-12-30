// A probe exists only inside disposable copies. Workload measurements and
// delivered patches never contain this code. Binding data contains no inputs.
export type Shape = 'int' | 'uint' | 'float' | 'bool' | 'string' | 'ints' | 'uints' | 'strings' | 'json';

export type Binding = {
  name: string;
  line: number; // one-based declaration line
  parameters: Shape[];
  parameterLengths?: (number | null)[];
  signature: string; // stable signature excluding whitespace and the function body
};

export type ProbeMode = 'record' | 'replay';

// For runtimes without file access. This data is passed only to an adapter
// in the private instrumented copy. The prefix is new on every invocation.
export type Inline = { payload?: string; prefix: string };

export interface Adapter {
  languages: readonly string[];
  inline?: boolean;
  // The program to build instead of the workload's own, where the probe is one by itself.
  entry?(mode: ProbeMode): string | undefined;
  // root is the snapshot that holds the file, for adapters that read the
  // types a signature names from the files next to it.
  discover(text: string, file: string, root?: string): Binding[];
  instrument(
    text: string,
    file: string,
    target: Binding,
    mode: ProbeMode,
    inline?: Inline,
    root?: string,
  ): string | undefined;
}

// UTF-8 JSON Lines, one complete JSON object per line. Use the absolute file
// paths supplied by the coordinator. No probe data goes to stdout or stderr.
// FAST_ANYTHING_OUTPUT in record mode gets {args:[...]}, optionally including
// value, after (arguments after the call), ns (elapsed time in nanoseconds).
// Capture BEFORE any mutation. Limit to 16 records and 8 MiB total. Skip
// unsupported values and inputs over 2 MiB. Keep executing the application.
// FAST_ANYTHING_INPUT in replay mode contains compact JSON argument arrays,
// e.g. [[1,2,1]] followed by a newline for a single array parameter. At the
// first call of this function, invoke it once per line, in order, and append
// {value:<return>,after:[...]} to FAST_ANYTHING_OUTPUT. Then exit successfully.
// Include all arguments in after, even for immutable types. A probe error
// fails closed. Never evaluate data as code or shell commands. Numeric JSON
// is limited to exact IEEE-754-safe integers. Encode wider returns as strings.
