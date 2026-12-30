import type { ProbeMode } from './types.js';
import { entryAdapter, type Site } from './scripting/source.js';
import { encoder, decoder } from './dynamic/tcl.js';

function tclSites(text: string) {
  if (
    /\\\r?\n|\b(?:rename|namespace|interp|eval|uplevel|upvar|trace|tailcall|yield|coroutine)\b/.test(text)
  )
    return [];
  const found: Site[] = [];
  const names = new Set<string>(),
    ambiguous = new Set<string>();
  // A second definition in a dynamic script is ambiguous too.
  for (const name of text.matchAll(/\bproc\s+(?:::)?([a-z_]\w*)/gi)) {
    if (names.has(name[1]!)) ambiguous.add(name[1]!);
    names.add(name[1]!);
  }
  const header = /proc[ \t]+([a-zA-Z_]\w*)[ \t]+(?:\{([\w\s]*)\}|([a-zA-Z_]\w*))[ \t]+\{/y;
  let braces = 0,
    brackets = 0,
    quoted = false,
    start = true,
    line = 1;
  for (let i = 0; i < text.length; i++) {
    const c = text[i]!;
    if (c === '\n') line++;
    if (c === '\\') {
      i++;
      continue;
    }
    if (braces) {
      if (c === '{') braces++;
      if (c === '}') braces--;
      continue;
    }
    if (c === '"') {
      quoted = !quoted;
      continue;
    }
    if (quoted) continue;
    if (c === '[') {
      brackets++;
      start = false;
      continue;
    }
    if (c === ']') {
      if (--brackets < 0) return [];
      continue;
    }
    if (c === '{') {
      braces++;
      start = false;
      continue;
    }
    if (c === '}') return [];
    if (brackets) continue;
    if (c === ';' || c === '\n') {
      start = true;
      continue;
    }
    if (!start || /\s/.test(c)) continue;
    if (c === '#') {
      const end = text.indexOf('\n', i);
      if (end < 0) break;
      i = end - 1;
      continue;
    }
    start = false;
    header.lastIndex = i;
    const match = header.exec(text);
    if (!match) continue;
    const name = match[1]!,
      raw = (match[2] ?? match[3]!).trim();
    const args = raw ? raw.split(/\s+/) : [];
    if (
      ambiguous.has(name) ||
      args.length > 32 ||
      new Set(args).size !== args.length ||
      args.some((a) => !/^[a-zA-Z_]\w*$/.test(a) || a === 'args')
    )
      continue;
    found.push({
      names: args,
      entry: header.lastIndex,
      binding: {
        name,
        line,
        signature: name + '(' + args.join(',') + ')',
        parameters: args.map(() => 'json'),
      },
    });
  }
  return braces || brackets || quoted ? [] : found;
}

function emit(site: Site, mode: ProbeMode) {
  const record = mode === 'record';
  const values = site.names.map((n) => '$' + n).join(' ');
  // Tcl arguments are passed by value. For supported procs, replay's
  // validated input array is exactly the caller-visible state after a call.
  return String.raw`
  if {![info exists ::__fa_probe_busy]${record ? ' && (![info exists ::__fa_probe_count] || $::__fa_probe_count < 16)' : ''}} {
    set ::__fa_probe_busy 1
    try {
      ${encoder}
      proc ::__fa_probe_write {row} {
          set f [open $::env(FAST_ANYTHING_OUTPUT) ab]
          set bytes [encoding convertto utf-8 "$row\n"]
          seek $f 0 end
          if {[tell $f]+[string length $bytes] <= ${record ? 8388608 : 33554432}} {
              puts -nonewline $f $bytes
          } else {${record ? 'set ::__fa_probe_count 16' : 'exit 86'}}
          close $f
      }
      ${
        record
          ? String.raw`
      set __fa_probe_args [list ${values}]
      set __fa_probe_parts {}
      foreach __fa_probe_v $__fa_probe_args {
          set __fa_probe_text [::__fa_probe_encode $__fa_probe_v 1]
          if {$__fa_probe_text eq ""} break
          lappend __fa_probe_parts $__fa_probe_text
      }
      set __fa_probe_before [format {[%s]} [join $__fa_probe_parts ,]]
      if {[llength $__fa_probe_parts] == ${site.names.length} && [::__fa_probe_fits $__fa_probe_before 2097152]} {
          set __fa_probe_value [::${site.binding.name} {*}$__fa_probe_args]
          set __fa_probe_encoded [::__fa_probe_encode $__fa_probe_value 0]
          if {$__fa_probe_encoded ne ""} {
              ::__fa_probe_write [format {{"args":%s,"after":%s,"value":%s}} $__fa_probe_before $__fa_probe_before $__fa_probe_encoded]
              incr ::__fa_probe_count
          }
          return $__fa_probe_value
      }`
          : String.raw`
      ${decoder}
      set __fa_probe_file [open $::env(FAST_ANYTHING_INPUT) r]
      fconfigure $__fa_probe_file -encoding utf-8 -translation auto
      while {[gets $__fa_probe_file __fa_probe_line] >= 0} {
          if {![::__fa_probe_fits $__fa_probe_line 2097152]} {exit 86}
          if {[catch {::__fa_probe_read $__fa_probe_line} __fa_probe_args]} {exit 86}
          if {[llength $__fa_probe_args] != ${site.names.length}} {exit 86}
          set __fa_probe_value [::${site.binding.name} {*}$__fa_probe_args]
          set __fa_probe_encoded [::__fa_probe_encode $__fa_probe_value 0]
          if {$__fa_probe_encoded eq ""} {exit 86}
          ::__fa_probe_write [format {{"after":%s,"value":%s}} $__fa_probe_line $__fa_probe_encoded]
      }
      close $__fa_probe_file
      exit 0`
      }
    } finally {unset ::__fa_probe_busy}
  }`;
}
export const tcl = entryAdapter('tcl', tclSites, emit);
