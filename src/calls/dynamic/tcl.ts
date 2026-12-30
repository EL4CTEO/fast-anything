// Tcl values have a string representation. Only canonical decimal tokens and
// canonical multi-element decimal lists can change representation losslessly.
// Tcl 9 removed string bytelength. Limit the character count before allocating
// the UTF-8 bytes that the probe actually reads and writes on either version.
export const encoder = String.raw`
    set ::__fa_probe_escapes [list "\\" "\\\\" "\"" "\\\""]
    for {set __fa_probe_i 0} {$__fa_probe_i < 32} {incr __fa_probe_i} {
        lappend ::__fa_probe_escapes [format %c $__fa_probe_i] [format {\u%04x} $__fa_probe_i]
    }
    proc ::__fa_probe_fits {value limit} {
        return [expr {[string length $value] <= $limit && [string length [encoding convertto utf-8 $value]] <= $limit}]
    }
    proc ::__fa_probe_encode {value before} {
        if {![::__fa_probe_fits $value [expr {$before ? 2097152 : 8388608}]]} {return ""}
        if {[regexp {^(?:0|-?[1-9][0-9]*)(?: (?:0|-?[1-9][0-9]*))*$} $value]} {
            if {[llength $value] > 300000} {return ""}
            set wide 0
            foreach number $value {
                if {[string length $number] > 17 || abs($number) > 9007199254740991} {
                    if {$before} {return ""}
                    set wide 1
                    break
                }
            }
            if {!$wide} {
                if {[llength $value] == 1} {return $value}
                return [format {[%s]} [join $value ,]]
            }
        }
        return [format {"%s"} [string map $::__fa_probe_escapes $value]]
    }`;

// Consume compact JSON without evaluating Tcl substitutions or commands.
// A list parameter contains integers only. Bare string parameters can carry
// arbitrary Tcl list text, including non-canonical spacing and quoting.
export const decoder = String.raw`
    proc ::__fa_probe_number {line pos} {
        if {![regexp -indices -start $pos -- {-?(?:0|[1-9][0-9]*)} $line span]} {exit 86}
        lassign $span start end
        if {$start != $pos || $end-$start > 16} {exit 86}
        set v [string range $line $start $end]
        if {abs($v) > 9007199254740991} {exit 86}
        return [list $v [expr {$end+1}]]
    }
    proc ::__fa_probe_string {line pos} {
        set result ""
        set simple [dict create 34 34 47 47 92 92 98 8 102 12 110 10 114 13 116 9]
        while {[regexp -indices -start $pos -- {["\\\x00-\x1f]} $line span]} {
            set i [lindex $span 0]
            append result [string range $line $pos $i-1]
            set c [scan [string index $line $i] %c]
            set pos [expr {$i+1}]
            if {$c == 34} {return [list $result $pos]}
            if {$c != 92} {exit 86}
            set esc [scan [string index $line $pos] %c]
            incr pos
            if {$esc == 117} {
                set hex [string range $line $pos $pos+3]
                if {![regexp {^[A-Fa-f0-9]{4}$} $hex]} {exit 86}
                set code [scan $hex %x]
                incr pos 4
                if {$code >= 0xd800 && $code <= 0xdbff} {
                    set pair [string range $line $pos $pos+5]
                    if {![regexp {^\\u([dD][c-fC-F][0-9a-fA-F]{2})$} $pair _ lower]} {exit 86}
                    set low [scan $lower %x]
                    if {[package vcompare [info tclversion] 9] >= 0} {
                        set code [expr {0x10000 + ($code-0xd800)*1024 + ($low-0xdc00)}]
                    } else {
                        append result [format %c $code]
                        set code $low
                    }
                    incr pos 6
                } elseif {$code >= 0xdc00 && $code <= 0xdfff} {exit 86}
            } elseif {[dict exists $simple $esc]} {
                set code [dict get $simple $esc]
            } else {exit 86}
            append result [format %c $code]
        }
        exit 86
    }
    proc ::__fa_probe_read {line} {
        if {[string index $line 0] ne "\["} {exit 86}
        set pos 1
        set result {}
        if {[string index $line $pos] ne "\]"} {
            while {1} {
                set c [string index $line $pos]
                if {$c eq "\""} {
                    lassign [::__fa_probe_string $line [expr {$pos+1}]] v pos
                } elseif {$c eq "\["} {
                    incr pos
                    set v {}
                    if {[string index $line $pos] ne "\]"} {
                        while {1} {
                            lassign [::__fa_probe_number $line $pos] n pos
                            lappend v $n
                            if {[llength $v] > 300000} {exit 86}
                            if {[string index $line $pos] ne ","} break
                            incr pos
                        }
                    }
                    if {[string index $line $pos] ne "\]"} {exit 86}
                    incr pos
                } else {
                    lassign [::__fa_probe_number $line $pos] v pos
                }
                lappend result $v
                if {[llength $result] > 32} {exit 86}
                if {[string index $line $pos] ne ","} break
                incr pos
            }
        }
        if {[string range $line $pos end] ne "\]"} {exit 86}
        return $result
    }`;
