// fast-anything's PowerShell bridge: JSON for PowerShell values, the native call into a Rust port,
// the profiler, the recorder and the wrappers that stand in for a function. Compiled by Add-Type,
// so it sticks to C# 5 (Windows PowerShell 5.1); FA_CORE is defined on PowerShell 7+.
using System;
using System.Collections;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Management.Automation;
using System.Management.Automation.Language;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

namespace FastAnything
{
    public class Unsupported : Exception
    {
        public Unsupported(string what) : base(what) { }
    }

    public static class Json
    {
        static readonly CultureInfo Inv = CultureInfo.InvariantCulture;

        /// A PowerShell value as JSON. result: what a port can't give back the same (a PSCustomObject,
        /// an [ordered] dictionary) is unsupported too.
        public static string Enc(object v, bool result)
        {
            StringBuilder sb = new StringBuilder();
            Write(sb, v, result, 0);
            return sb.ToString();
        }

        public static void Str(StringBuilder sb, string s)
        {
            sb.Append('"');
            for (int i = 0; i < s.Length; i++)
            {
                char c = s[i];
                if (char.IsHighSurrogate(c))
                {
                    if (i + 1 >= s.Length || !char.IsLowSurrogate(s[i + 1])) throw new Unsupported("binary string");
                    sb.Append(c).Append(s[++i]);
                    continue;
                }
                if (char.IsLowSurrogate(c)) throw new Unsupported("binary string");
                switch (c)
                {
                    case '"': sb.Append("\\\""); break;
                    case '\\': sb.Append("\\\\"); break;
                    case '\n': sb.Append("\\n"); break;
                    case '\r': sb.Append("\\r"); break;
                    case '\t': sb.Append("\\t"); break;
                    default:
                        if (c < 32) sb.Append("\\u").Append(((int)c).ToString("x4", Inv));
                        else sb.Append(c);
                        break;
                }
            }
            sb.Append('"');
        }

        public static string Num(double d)
        {
            if (double.IsNaN(d)) return "{\"$float\":\"NaN\"}";
            if (double.IsPositiveInfinity(d)) return "{\"$float\":\"Infinity\"}";
            if (double.IsNegativeInfinity(d)) return "{\"$float\":\"-Infinity\"}";
            if (d == 0) return 1 / d < 0 ? "-0.0" : "0.0";
            string s = d.ToString("R", Inv);
            if (double.Parse(s, NumberStyles.Float, Inv) != d) s = d.ToString("G17", Inv);
            return s.IndexOfAny(new char[] { '.', 'E', 'e' }) < 0 ? s + ".0" : s;
        }

        static void Write(StringBuilder sb, object v, bool result, int depth)
        {
            if (depth > 64) throw new Unsupported("nesting deeper than 64");
            if (v == null || v is DBNull || v == System.Management.Automation.Internal.AutomationNull.Value)
            {
                sb.Append("null");
                return;
            }
            PSObject pso = v as PSObject;
            if (pso != null)
            {
                if (pso.BaseObject is PSCustomObject)
                {
                    if (result) throw new Unsupported("PSCustomObject result");
                    sb.Append('{');
                    bool firstProp = true;
                    foreach (PSPropertyInfo p in pso.Properties)
                    {
                        if (!firstProp) sb.Append(',');
                        firstProp = false;
                        Str(sb, p.Name);
                        sb.Append(':');
                        Write(sb, p.Value, result, depth + 1);
                    }
                    sb.Append('}');
                    return;
                }
                v = pso.BaseObject;
            }
            if (v is bool) { sb.Append((bool)v ? "true" : "false"); return; }
            if (v is SwitchParameter) { sb.Append(((SwitchParameter)v).IsPresent ? "true" : "false"); return; }
            string s = v as string;
            if (s != null) { Str(sb, s); return; }
            if (v is char) { Str(sb, v.ToString()); return; }
            if (v is int || v is long || v is short || v is byte || v is sbyte || v is ushort || v is uint)
            {
                sb.Append(Convert.ToInt64(v, Inv).ToString(Inv));
                return;
            }
            if (v is ulong)
            {
                if ((ulong)v > long.MaxValue) throw new Unsupported("UInt64 above Int64");
                sb.Append(((ulong)v).ToString(Inv));
                return;
            }
            if (v is double) { sb.Append(Num((double)v)); return; }
            if (v is float) { sb.Append(Num(double.Parse(((float)v).ToString("R", Inv), NumberStyles.Float, Inv))); return; }
            IDictionary map = v as IDictionary;
            if (map != null)
            {
                if (result && !(v is Hashtable)) throw new Unsupported(TypeName(v) + " result");
                sb.Append('{');
                bool first = true;
                foreach (DictionaryEntry e in map)
                {
                    object k = e.Key is PSObject ? ((PSObject)e.Key).BaseObject : e.Key;
                    if (!(k is string)) throw new Unsupported("dictionary key that isn't a string");
                    if (!first) sb.Append(',');
                    first = false;
                    Str(sb, (string)k);
                    sb.Append(':');
                    Write(sb, e.Value, result, depth + 1);
                }
                sb.Append('}');
                return;
            }
            if (v is Array || v is IList)
            {
                sb.Append('[');
                bool first = true;
                foreach (object item in (IEnumerable)v)
                {
                    if (!first) sb.Append(',');
                    first = false;
                    Write(sb, item, result, depth + 1);
                }
                sb.Append(']');
                return;
            }
            throw new Unsupported(TypeName(v));
        }

        static string TypeName(object v)
        {
            string n = v.GetType().FullName;
            return n.StartsWith("System.", StringComparison.Ordinal) ? n.Substring(7) : n;
        }

        // ---------------------------------------------------------------- reading

        /// JSON as PowerShell values: Int32 (Int64 or Double when it doesn't fit), Double, String,
        /// Boolean, object[] and Hashtable. {"$float": "NaN" | "Infinity" | "-Infinity"} is that number.
        public static object Dec(string s)
        {
            int i = 0;
            object v = Value(s, ref i);
            Space(s, ref i);
            if (i != s.Length) throw new FormatException("bad JSON at " + i);
            return v;
        }

        static void Space(string s, ref int i)
        {
            while (i < s.Length && (s[i] == ' ' || s[i] == '\n' || s[i] == '\r' || s[i] == '\t')) i++;
        }

        static object Value(string s, ref int i)
        {
            Space(s, ref i);
            if (i >= s.Length) throw new FormatException("bad JSON: ends early");
            char c = s[i];
            if (c == '"') return Text(s, ref i);
            if (c == '[')
            {
                i++;
                List<object> items = new List<object>();
                Space(s, ref i);
                if (s[i] == ']') { i++; return items.ToArray(); }
                while (true)
                {
                    items.Add(Value(s, ref i));
                    Space(s, ref i);
                    if (s[i] == ',') { i++; continue; }
                    if (s[i] == ']') { i++; return items.ToArray(); }
                    throw new FormatException("bad JSON at " + i);
                }
            }
            if (c == '{')
            {
                i++;
                Hashtable map = new Hashtable(StringComparer.Ordinal);
                Space(s, ref i);
                if (s[i] == '}') { i++; return map; }
                while (true)
                {
                    Space(s, ref i);
                    string k = Text(s, ref i);
                    Space(s, ref i);
                    if (s[i] != ':') throw new FormatException("bad JSON at " + i);
                    i++;
                    map[k] = Value(s, ref i);
                    Space(s, ref i);
                    if (s[i] == ',') { i++; continue; }
                    if (s[i] == '}') { i++; break; }
                    throw new FormatException("bad JSON at " + i);
                }
                if (map.Count == 1 && map["$float"] is string)
                {
                    string f = (string)map["$float"];
                    if (f == "NaN") return double.NaN;
                    if (f == "Infinity") return double.PositiveInfinity;
                    if (f == "-Infinity") return double.NegativeInfinity;
                }
                return map;
            }
            if (string.CompareOrdinal(s, i, "true", 0, 4) == 0) { i += 4; return true; }
            if (string.CompareOrdinal(s, i, "false", 0, 5) == 0) { i += 5; return false; }
            if (string.CompareOrdinal(s, i, "null", 0, 4) == 0) { i += 4; return null; }
            int start = i;
            bool real = false;
            while (i < s.Length && (char.IsDigit(s[i]) || s[i] == '-' || s[i] == '+' || s[i] == '.' || s[i] == 'e' || s[i] == 'E'))
            {
                if (s[i] == '.' || s[i] == 'e' || s[i] == 'E') real = true;
                i++;
            }
            if (i == start) throw new FormatException("bad JSON at " + i);
            string n = s.Substring(start, i - start);
            long whole;
            if (!real && long.TryParse(n, NumberStyles.AllowLeadingSign, Inv, out whole))
            {
                if (whole >= int.MinValue && whole <= int.MaxValue) return (int)whole;
                return whole;
            }
            return double.Parse(n, NumberStyles.Float, Inv);
        }

        static string Text(string s, ref int i)
        {
            if (s[i] != '"') throw new FormatException("bad JSON at " + i);
            i++;
            StringBuilder sb = new StringBuilder();
            while (true)
            {
                char c = s[i++];
                if (c == '"') return sb.ToString();
                if (c != '\\') { sb.Append(c); continue; }
                c = s[i++];
                switch (c)
                {
                    case 'n': sb.Append('\n'); break;
                    case 'r': sb.Append('\r'); break;
                    case 't': sb.Append('\t'); break;
                    case 'b': sb.Append('\b'); break;
                    case 'f': sb.Append('\f'); break;
                    case 'u':
                        sb.Append((char)int.Parse(s.Substring(i, 4), NumberStyles.HexNumber, Inv));
                        i += 4;
                        break;
                    default: sb.Append(c); break;
                }
            }
        }
    }

    // -------------------------------------------------------------------- the native library

    public sealed class Lib
    {
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        delegate IntPtr CallFn(byte[] input, UIntPtr len, out UIntPtr outLen);

        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        delegate void FreeFn(IntPtr ptr, UIntPtr len);

#if !FA_CORE
        [DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr LoadLibraryW(string path);

        [DllImport("kernel32", CharSet = CharSet.Ansi, SetLastError = true, BestFitMapping = false)]
        static extern IntPtr GetProcAddress(IntPtr module, string name);
#endif

        readonly CallFn call;
        readonly FreeFn free;

        static IntPtr Symbol(IntPtr module, string name)
        {
#if FA_CORE
            return NativeLibrary.GetExport(module, name);
#else
            IntPtr p = GetProcAddress(module, name);
            if (p == IntPtr.Zero) throw new EntryPointNotFoundException(name);
            return p;
#endif
        }

        public Lib(string path)
        {
#if FA_CORE
            IntPtr module = NativeLibrary.Load(path);
#else
            IntPtr module = LoadLibraryW(path);
            if (module == IntPtr.Zero) throw new DllNotFoundException(path);
#endif
            call = (CallFn)Marshal.GetDelegateForFunctionPointer(Symbol(module, "fa_call"), typeof(CallFn));
            free = (FreeFn)Marshal.GetDelegateForFunctionPointer(Symbol(module, "fa_free"), typeof(FreeFn));
        }

        public string Call(string json)
        {
            byte[] input = Encoding.UTF8.GetBytes(json);
            UIntPtr n;
            IntPtr p = call(input, (UIntPtr)input.Length, out n);
            byte[] reply = new byte[(int)n];
            Marshal.Copy(p, reply, 0, reply.Length);
            free(p, n);
            return Encoding.UTF8.GetString(reply);
        }
    }

    // -------------------------------------------------------------------- wrappers

    /// The PowerShell that stands in for a function: the same parameters (attributes, types and
    /// defaults copied from the original), and a body that profiles, records or calls the port.
    public static class Shim
    {
        static List<ParameterAst> Parameters(ScriptBlock f, out string text)
        {
            FunctionDefinitionAst def = f.Ast as FunctionDefinitionAst;
            List<ParameterAst> list = new List<ParameterAst>();
            text = "param()";
            if (def == null) return list;
            if (def.Parameters != null)
            {
                List<string> parts = new List<string>();
                foreach (ParameterAst p in def.Parameters) { list.Add(p); parts.Add(p.Extent.Text); }
                text = "param(" + string.Join(", ", parts.ToArray()) + ")";
            }
            else if (def.Body != null && def.Body.ParamBlock != null)
            {
                foreach (ParameterAst p in def.Body.ParamBlock.Parameters) list.Add(p);
                StringBuilder attributes = new StringBuilder();
                foreach (AttributeAst a in def.Body.ParamBlock.Attributes)
                {
                    if (a.Extent.EndOffset <= def.Body.ParamBlock.Extent.StartOffset) attributes.Append(a.Extent.Text);
                }
                text = attributes + def.Body.ParamBlock.Extent.Text;
            }
            return list;
        }

        static bool HasCmdletBinding(ScriptBlock f, List<ParameterAst> ps)
        {
            foreach (Attribute a in f.Attributes)
            {
                if (a is CmdletBindingAttribute) return true;
            }
            FunctionDefinitionAst def = f.Ast as FunctionDefinitionAst;
            if (def != null && def.Body != null && def.Body.ParamBlock != null)
            {
                foreach (AttributeAst a in def.Body.ParamBlock.Attributes)
                {
                    if (a.TypeName.GetReflectionAttributeType() == typeof(CmdletBindingAttribute)) return true;
                }
            }
            foreach (ParameterAst p in ps)
            {
                foreach (AttributeBaseAst a in p.Attributes)
                {
                    if (a.TypeName.GetReflectionAttributeType() == typeof(ParameterAttribute)) return true;
                }
            }
            return false;
        }

        public static string Build(ScriptBlock f, string mode, int n)
        {
            string head;
            List<ParameterAst> ps = Parameters(f, out head);
            List<string> values = new List<string>();
            foreach (ParameterAst p in ps) values.Add(p.Name.Extent.Text);
            string list = values.Count == 0 ? "@()" : values.Count == 1 ? "(," + values[0] + ")" : "(" + string.Join(", ", values.ToArray()) + ")";
            string forward = HasCmdletBinding(f, ps) ? "@PSBoundParameters" : "@PSBoundParameters @args";
            string nl = "\n";
            if (mode == "profile")
            {
                return head + nl + "[FastAnything.Prof]::Enter(" + n + ")" + nl
                    + "try { & ([FastAnything.Prof]::F[" + n + "]) " + forward + " } finally { [FastAnything.Prof]::Leave() }" + nl;
            }
            if (mode == "record")
            {
                return head + nl
                    + "if ([FastAnything.Rec]::Inside) { & ([FastAnything.Rec]::F) " + forward + "; return }" + nl
                    + "$__fa_slot = [FastAnything.Rec]::Begin(" + list + ")" + nl
                    + "try { $__fa_out = @(& ([FastAnything.Rec]::F) " + forward + ") } catch { [FastAnything.Rec]::Raised($__fa_slot, $_); throw }" + nl
                    + "[FastAnything.Rec]::End($__fa_slot, $__fa_out, " + list + ")" + nl
                    + "foreach ($__fa_item in $__fa_out) { ,$__fa_item }" + nl;
            }
            // the port; a value it can't take (see Json) goes to the original instead
            return head + nl
                + "$__fa_out = [FastAnything.Port]::Call(" + n + ", " + list + ")" + nl
                + "if ([object]::ReferenceEquals($__fa_out, [FastAnything.Port]::Original)) { & ([FastAnything.Port]::F[" + n + "]) " + forward + " }" + nl
                + "elseif ($null -ne $__fa_out) { if ($__fa_out -is [array] -and $__fa_out.Count -gt 1) { $__fa_out } else { ,$__fa_out } }" + nl;
        }

        /// What Rec calls the original through, by position: { param($f, $a) @(& $f -x:$a[0] ...) }.
        public static string Positional(ScriptBlock f)
        {
            string head;
            List<ParameterAst> ps = Parameters(f, out head);
            StringBuilder sb = new StringBuilder("param($__fa_f, $__fa_a) & $__fa_f");
            for (int i = 0; i < ps.Count; i++)
            {
                sb.Append(" -").Append(ps[i].Name.VariablePath.UserPath).Append(":$__fa_a[").Append(i).Append(']');
            }
            return sb.ToString();
        }
    }

    public static class Port
    {
        public static readonly object Original = new object();
        public static List<ScriptBlock> F = new List<ScriptBlock>();
        static readonly List<Lib> Libs = new List<Lib>();

        /// The port's number, or -1 when its library isn't there (not built on this machine).
        public static int Load(string path, ScriptBlock original)
        {
            if (!File.Exists(path)) return -1;
            Lib lib = new Lib(path);
            lock (Libs)
            {
                Libs.Add(lib);
                F.Add(original);
                return Libs.Count - 1;
            }
        }

        public static object Call(int n, object[] args)
        {
            string input;
            try { input = Json.Enc(args, false); }
            catch (Unsupported) { return Original; }
            Hashtable reply = (Hashtable)Json.Dec(Libs[n].Call(input));
            if (reply.ContainsKey("error")) throw new RuntimeException("fast-anything: " + reply["error"]);
            return reply["ok"];
        }
    }

    // -------------------------------------------------------------------- the profiler

    public static class Prof
    {
        public static List<ScriptBlock> F = new List<ScriptBlock>();
        static long[] calls = new long[0], own = new long[0], cum = new long[0];
        static int[] depth = new int[0];
        static readonly object Gate = new object();
        static readonly Stopwatch Clock = Stopwatch.StartNew();

        /// One thread's stack of running calls. Every thread's is kept in All, so that Save, which
        /// runs on whichever thread ends the app (the --duration timer's), sees the calls still
        /// running on the others.
        sealed class Frames
        {
            public int[] Fn = new int[32];
            public long[] Start = new long[32], Child = new long[32];
            public volatile int Top;
        }

        [ThreadStatic] static Frames mine;
        static readonly List<Frames> All = new List<Frames>();

        public static int Add(ScriptBlock f, int n)
        {
            lock (Gate)
            {
                while (F.Count <= n) F.Add(null);
                F[n] = f;
                if (calls.Length <= n)
                {
                    Array.Resize(ref calls, n + 64);
                    Array.Resize(ref own, n + 64);
                    Array.Resize(ref cum, n + 64);
                    Array.Resize(ref depth, n + 64);
                }
            }
            return n;
        }

        public static void Enter(int n)
        {
            Frames f = mine;
            if (f == null)
            {
                f = new Frames();
                lock (Gate) All.Add(f);
                mine = f;
            }
            int top = f.Top;
            if (top == f.Fn.Length)
            {
                Array.Resize(ref f.Fn, top * 2);
                Array.Resize(ref f.Start, top * 2);
                Array.Resize(ref f.Child, top * 2);
            }
            f.Fn[top] = n;
            f.Child[top] = 0;
            depth[n]++;
            f.Start[top] = Clock.ElapsedTicks;
            f.Top = top + 1; // last: Save, on another thread, only reads what is below Top
        }

        public static void Leave()
        {
            long now = Clock.ElapsedTicks;
            Frames f = mine;
            if (f == null || f.Top == 0) return;
            int top = f.Top - 1;
            int n = f.Fn[top];
            long took = now - f.Start[top];
            lock (Gate)
            {
                calls[n]++;
                own[n] += took - f.Child[top];
                if (--depth[n] == 0) cum[n] += took; // recursion counts once, from the outermost call
                if (top > 0) f.Child[top - 1] += took;
                f.Top = top; // with the totals: Save never sees the call both running and finished
            }
        }

        /// {"wall": seconds, "stats": {"<n>": [calls, own seconds, total seconds]}}. Calls still
        /// running (the app was stopped) count up to now.
        public static void Save(string path, double wall)
        {
            StringBuilder sb = new StringBuilder();
            CultureInfo inv = CultureInfo.InvariantCulture;
            lock (Gate)
            {
                long[] c = (long[])calls.Clone(), o = (long[])own.Clone(), t = (long[])cum.Clone();
                bool[] seen = new bool[c.Length];
                // the calls still running, on every thread: each stack from its innermost call out
                Frames[] stacks = All.ToArray();
                int[] tops = new int[stacks.Length];
                for (int k = 0; k < stacks.Length; k++) tops[k] = stacks[k].Top;
                long now = Clock.ElapsedTicks; // after the tops: a call below one started before now
                for (int k = 0; k < stacks.Length; k++)
                {
                    Frames f = stacks[k];
                    long inner = 0; // the running call just inside this one
                    for (int i = tops[k] - 1; i >= 0; i--)
                    {
                        int n = f.Fn[i];
                        long took = now - f.Start[i];
                        c[n]++;
                        o[n] += took - f.Child[i] - inner;
                        inner = took;
                        seen[n] = true;
                    }
                }
                for (int k = 0; k < stacks.Length; k++)
                {
                    Frames f = stacks[k];
                    for (int i = 0; i < tops[k]; i++)
                    {
                        int n = f.Fn[i];
                        if (seen[n]) { t[n] += now - f.Start[i]; seen[n] = false; }
                    }
                }
                sb.Append("{\"wall\":").Append(wall.ToString("R", inv)).Append(",\"stats\":{");
                bool first = true;
                for (int n = 0; n < c.Length; n++)
                {
                    if (c[n] == 0) continue;
                    if (!first) sb.Append(',');
                    first = false;
                    sb.Append('"').Append(n).Append("\":[").Append(c[n]).Append(',')
                        .Append(((double)o[n] / Stopwatch.Frequency).ToString("R", inv)).Append(',')
                        .Append(((double)t[n] / Stopwatch.Frequency).ToString("R", inv)).Append(']');
                }
                sb.Append("}}");
            }
            File.WriteAllText(path, sb.ToString());
        }
    }

    // -------------------------------------------------------------------- the recorder

    public static class Rec
    {
        public static ScriptBlock F;
        public static bool Inside;
        static ScriptBlock positional;
        static int limit = 500;
        static long calls, skipped, ticks;
        static bool mutates;
        static readonly List<string> Kept = new List<string>();
        static readonly List<object[]> KeptArgs = new List<object[]>();
        static readonly List<string> Why = new List<string>();
        static readonly Random Pick = new Random(0xFA57);
        static string pending;
        static long started;

        public static void Set(ScriptBlock f, int max)
        {
            F = f;
            limit = max;
            positional = ScriptBlock.Create(Shim.Positional(f));
        }

        static void Skip(string why)
        {
            skipped++;
            if (!Why.Contains(why)) Why.Add(why);
        }

        /// The slot this call is kept in, or -1. The clock starts last.
        public static int Begin(object[] args)
        {
            Inside = true;
            calls++;
            int slot = Kept.Count < limit ? Kept.Count : Pick.Next(0, (int)Math.Min(calls, int.MaxValue));
            pending = null;
            if (slot < limit)
            {
                try { pending = Json.Enc(args, false); }
                catch (Unsupported e) { Skip(e.Message); slot = -1; }
            }
            else slot = -1;
            started = Stopwatch.GetTimestamp();
            return slot;
        }

        static void Store(int slot, string line, object[] args)
        {
            if (slot == Kept.Count) { Kept.Add(line); KeptArgs.Add(args); }
            else { Kept[slot] = line; KeptArgs[slot] = args; }
        }

        public static void Raised(int slot, ErrorRecord error)
        {
            ticks += Stopwatch.GetTimestamp() - started;
            Inside = false;
            if (slot < 0 || pending == null) return;
            string kind = error != null && error.Exception != null ? error.Exception.GetType().Name : "error";
            StringBuilder sb = new StringBuilder("{\"args\":").Append(pending).Append(",\"raises\":");
            Json.Str(sb, kind);
            Store(slot, sb.Append('}').ToString(), null);
        }

        /// What a function gave its caller: nothing is null, one value is that value, more are an array.
        public static object Shape(IList items)
        {
            if (items == null || items.Count == 0) return null;
            if (items.Count == 1) return items[0];
            return items;
        }

        public static void End(int slot, object[] output, object[] args)
        {
            ticks += Stopwatch.GetTimestamp() - started;
            Inside = false;
            if (slot < 0 || pending == null) return;
            try
            {
                if (Json.Enc(args, false) != pending) mutates = true;
                Store(slot, "{\"args\":" + pending + ",\"result\":" + Json.Enc(Shape(output), true) + "}", (object[])Json.Dec(pending));
            }
            catch (Unsupported e) { Skip(e.Message); }
        }

        // ---------------------------------------------------------------- derived cases

        static readonly string[] NonAscii = { "é", "日本", "\U0001f44d\U0001f3fd", "é" };

        static List<string> Chars(string s)
        {
            List<string> o = new List<string>();
            for (int i = 0; i < s.Length; i++)
            {
                if (char.IsHighSurrogate(s[i]) && i + 1 < s.Length) { o.Add(s.Substring(i, 2)); i++; }
                else o.Add(s.Substring(i, 1));
            }
            return o;
        }

        static string Join(List<string> chars, int from, int count)
        {
            return string.Concat(chars.GetRange(from, count).ToArray());
        }

        static List<object> Edges(object v)
        {
            List<object> o = new List<object>();
            if (v is int || v is long)
            {
                long x = Convert.ToInt64(v);
                foreach (int e in new int[] { 0, 1, -1 }) if (e != x) o.Add(e);
            }
            else if (v is double)
            {
                foreach (double e in new double[] { 0.0, -0.0, 1.0, -1.0, 1e300, 5e-324, double.NaN, double.PositiveInfinity, double.NegativeInfinity })
                {
                    if (!e.Equals((double)v) || (e == 0 && 1 / e != 1 / (double)v)) o.Add(e);
                }
            }
            else if (v is string)
            {
                string s = (string)v;
                List<string> c = Chars(s);
                int mid = c.Count / 2;
                foreach (string e in new string[] { Join(c, 0, mid) + NonAscii[0] + Join(c, mid, c.Count - mid), s + NonAscii[1], NonAscii[2] + s, s + NonAscii[3], "" })
                {
                    if (e != s) o.Add(e);
                }
            }
            else if (v is object[] && ((object[])v).Length > 0)
            {
                object[] a = (object[])v;
                o.Add(new object[0]);
                List<object> first = Edges(a[0]);
                for (int i = 0; i < first.Count && i < 4; i++)
                {
                    object[] c = (object[])a.Clone();
                    c[0] = first[i];
                    o.Add(c);
                }
            }
            return o;
        }

        static object Small(object v)
        {
            if (v is string)
            {
                List<string> c = Chars((string)v);
                return c.Count > 64 ? Join(c, 0, 64) : v;
            }
            object[] a = v as object[];
            if (a != null && a.Length > 8) { object[] s = new object[8]; Array.Copy(a, s, 8); return s; }
            return v;
        }

        static object Bigger(object v, int factor)
        {
            if (v is string)
            {
                string s = (string)v;
                int n = Chars(s).Count;
                if (n == 0 || n * factor > 4096) return null;
                StringBuilder sb = new StringBuilder();
                for (int i = 0; i < factor; i++) sb.Append(s);
                return sb.ToString();
            }
            object[] a = v as object[];
            if (a == null || a.Length == 0 || a.Length * factor > 4096) return null;
            object[] big = new object[a.Length * factor];
            for (int i = 0; i < factor; i++) Array.Copy(a, 0, big, i * a.Length, a.Length);
            return big;
        }

        static List<object> Variants(object v, Random random)
        {
            List<object> o = new List<object>();
            List<string> chars = v is string ? Chars((string)v) : null;
            object[] a = v as object[];
            int n = chars != null ? chars.Count : a != null ? a.Length : 0;
            if (n < 2) return o;
            foreach (int len in new int[] { 0, 1, 2, 3, 5, 8, 13, 21, 34, 55 })
            {
                if (len >= n) break;
                for (int rep = 0; rep < (len < 2 ? 1 : 3); rep++)
                {
                    int from = random.Next(0, n - len + 1);
                    if (chars != null) o.Add(Join(chars, from, len));
                    else { object[] s = new object[len]; Array.Copy(a, from, s, 0, len); o.Add(s); }
                }
            }
            return o;
        }

        static object[] With(object[] args, int i, object v)
        {
            object[] next = (object[])args.Clone();
            next[i] = v;
            return next;
        }

        static object Invoke(object[] args)
        {
            Collection<PSObject> output = positional.Invoke(F, args);
            object[] items = new object[output.Count];
            for (int i = 0; i < items.Length; i++) items[i] = output[i];
            return Shape(items);
        }

        /// Ticks the original took on args, or -1 if it failed there (outside its domain: not a
        /// fair test) or the case is already there.
        static long Attempt(object[] args, List<string> derived, HashSet<string> seen, string tag)
        {
            try
            {
                string enc = Json.Enc(args, false);
                if (!seen.Add(enc)) return -1;
                long t = Stopwatch.GetTimestamp();
                object r = Invoke((object[])Json.Dec(enc));
                long took = Stopwatch.GetTimestamp() - t;
                derived.Add("{\"args\":" + enc + ",\"result\":" + Json.Enc(r, true) + ",\"derived\":" + tag + "}");
                return took;
            }
            catch (Exception) { return -1; }
        }

        /// Called when the app ends: edge cases and shrunk inputs, answered by the original, then
        /// the recordings and their summary.
        public static void Save(string outPath, string metaPath)
        {
            Inside = true;
            List<string> derived = new List<string>();
            HashSet<string> seen = new HashSet<string>();
            double perSecond = Stopwatch.Frequency;
            if (F != null && positional != null)
            {
                long start = Stopwatch.GetTimestamp();
                long budget = (long)(1.5 * perSecond);
                bool[] grown = new bool[64];
                int sampled = 0;
                bool done = false;
                foreach (object[] args in KeptArgs)
                {
                    if (args == null) continue;
                    if (++sampled > 20 || done) break;
                    object[] small = new object[args.Length];
                    for (int i = 0; i < args.Length; i++) small[i] = Small(args[i]);
                    for (int i = 0; i < small.Length && !done; i++)
                    {
                        foreach (object e in Edges(small[i]))
                        {
                            if (derived.Count >= 100 || Stopwatch.GetTimestamp() - start > budget) { done = true; break; }
                            Attempt(With(small, i, e), derived, seen, "\"edge\"");
                        }
                        if (done || i >= grown.Length || grown[i] || Bigger(small[i], 4) == null) continue;
                        // much bigger inputs, only while their time (assumed quadratic) fits the budget
                        grown[i] = true;
                        long took;
                        try { long t = Stopwatch.GetTimestamp(); Invoke(small); took = Stopwatch.GetTimestamp() - t; }
                        catch (Exception) { continue; }
                        foreach (int factor in new int[] { 4, 16, 64, 256, 512 })
                        {
                            object big = Bigger(small[i], factor);
                            long left = budget - (Stopwatch.GetTimestamp() - start);
                            if (big == null || derived.Count >= 100 || took * 16 > left / 2) break;
                            took = Attempt(With(small, i, big), derived, seen, "\"edge\"");
                            if (took < 0) break;
                        }
                    }
                }
                int edges = derived.Count;
                start = Stopwatch.GetTimestamp();
                Random random = new Random(0xFA57);
                done = false;
                foreach (object[] args in KeptArgs)
                {
                    if (args == null || done) continue;
                    for (int i = 0; i < args.Length && !done; i++)
                    {
                        foreach (object smaller in Variants(args[i], random))
                        {
                            if (derived.Count >= 200 + edges || Stopwatch.GetTimestamp() - start > 3 * perSecond) { done = true; break; }
                            Attempt(With(args, i, smaller), derived, seen, "true");
                        }
                    }
                }
            }
            StringBuilder lines = new StringBuilder();
            foreach (string line in Kept) lines.Append(line).Append('\n');
            foreach (string line in derived) lines.Append(line).Append('\n');
            File.WriteAllText(outPath, lines.ToString(), new UTF8Encoding(false));
            StringBuilder meta = new StringBuilder();
            CultureInfo inv = CultureInfo.InvariantCulture;
            meta.Append("{\"calls\":").Append(calls).Append(",\"kept\":").Append(Kept.Count).Append(",\"skipped\":").Append(skipped);
            meta.Append(",\"unsupported\":[");
            for (int i = 0; i < Why.Count; i++) { if (i > 0) meta.Append(','); Json.Str(meta, Why[i]); }
            double ns = calls > 0 ? ticks / perSecond * 1e9 / calls : 0;
            meta.Append("],\"original_ns\":").Append(ns.ToString("R", inv));
            meta.Append(",\"mutates\":").Append(mutates ? "true" : "false").Append('}');
            File.WriteAllText(metaPath, meta.ToString(), new UTF8Encoding(false));
        }
    }

    // -------------------------------------------------------------------- one profiled or recorded run

    public static class Session
    {
        public static string Mode = "";
        static readonly Stopwatch Wall = new Stopwatch();
        static Timer stop;
        static int finished;

        static string Env(string name)
        {
            return Environment.GetEnvironmentVariable(name) ?? "";
        }

        public static void Start()
        {
            Mode = Env("FAST_ANYTHING_MODE");
            double after;
            if (double.TryParse(Env("FAST_ANYTHING_STOP_AFTER"), NumberStyles.Float, CultureInfo.InvariantCulture, out after) && after > 0)
            {
                // scan --duration: an app that runs until closed is ended here, with what it ran so far
                stop = new Timer(delegate { Finish(); Environment.Exit(0); }, null, (int)(after * 1000), Timeout.Infinite);
            }
            Wall.Start();
        }

        /// The wrapper for the function a marked line names (see powershell.rs).
        public static string Wrap(ScriptBlock f, int n)
        {
            if (Mode == "record")
            {
                int limit;
                if (!int.TryParse(Env("FAST_ANYTHING_RECORD_LIMIT"), out limit)) limit = 500;
                Rec.Set(f, limit);
            }
            else Prof.Add(f, n);
            return Shim.Build(f, Mode, n);
        }

        public static void Finish()
        {
            if (Interlocked.Exchange(ref finished, 1) != 0) return;
            Wall.Stop();
            if (Mode == "profile") Prof.Save(Env("FAST_ANYTHING_OUT"), Wall.Elapsed.TotalSeconds);
            if (Mode == "record") Rec.Save(Env("FAST_ANYTHING_RECORD_OUT"), Env("FAST_ANYTHING_RECORD_META"));
        }
    }
}
