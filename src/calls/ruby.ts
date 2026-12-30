import type { ProbeMode } from './types.js';
import { parameters, scriptAdapter, type Site } from './scripting/source.js';

// A method of a class carries the class that holds it: the receiver is then
// the first recorded argument.
type RubySite = Site & { owner?: string };
type Block = { kind: 'class' | 'module' | 'def' | 'other'; name?: string; site?: number };

function rubySites(code: string) {
  // Code that redefines methods at run time can change what a name calls.
  if (
    /\b(?:define_method|define_singleton_method|undef_method|remove_method|alias_method|alias|undef|class_eval|module_eval|instance_eval|eval|method_missing|prepend|refine)\b|^__END__\r?$/m.test(
      code,
    )
  )
    return [];
  const found: RubySite[] = [];
  const refused = new Set<number>();
  const names = new Set<string>();
  const ambiguous = new Set<string>();
  const header = /def[ \t]+([a-z_]\w*[?!]?)(?:[ \t]*\(([^()]*)\)[ \t]*|([ \t][^;(\r\n]*)?)(?=\r?\n|;)/y;
  const nameToken = /def\s+(?:(?:self|[A-Za-z_]\w*)\s*(?:\.|::)\s*)?([a-z_]\w*[?!]?)/y;
  // Methods Ruby itself calls while it builds, prints or compares an object.
  const special = /^(?:initialize\w*|to_s|inspect|hash|eql\?|respond_to_missing\?|freeze|dup|clone)$/;
  const constant = /(?:class|module)[ \t]+([A-Z]\w*(?:::[A-Z]\w*)*)(?![\w:.])/y;
  const stack: string[] = [];
  // One entry for every open block that ends with `end`.
  const blocks: Block[] = [];
  let previous = '',
    line = 1;
  let loopDo = false;
  const open = (block: Block) => {
    stack.push('end');
    blocks.push(block);
  };
  for (const token of code.matchAll(/\n|[a-zA-Z_]\w*[?!]?|::|&\.|\S/g)) {
    const t = token[0];
    const keyword = !['.', '&.', ':', '::'].includes(previous);
    if (t === '\n' || t === ';') {
      if (t === '\n') line++;
      previous = '';
      loopDo = false;
      continue;
    }
    if (t === '(') stack.push(')');
    else if (t === '[') stack.push(']');
    else if (t === '{') stack.push('}');
    else if ([')', ']', '}'].includes(t) || (keyword && t === 'end')) {
      if (stack.pop() !== t) return [];
      if (t === 'end') blocks.pop();
    } else if (keyword && t === 'def') {
      nameToken.lastIndex = header.lastIndex = token.index;
      const name = nameToken.exec(code)?.[1];
      if (name) {
        if (names.has(name)) ambiguous.add(name);
        names.add(name);
      }
      // At the top level, or straight inside named classes and modules with a class innermost.
      const holders = blocks.every(
        (block) => (block.kind === 'class' || block.kind === 'module') && block.name,
      );
      const direct =
        stack.length === blocks.length && holders && (!blocks.length || blocks.at(-1)!.kind === 'class');
      const match = direct && !previous && header.exec(code);
      let site: number | undefined;
      if (match) {
        const name = match[1]!;
        const list = match[2] ?? match[3] ?? '';
        const args = list.trim() ? parameters(list) : [];
        if (
          !special.test(name) &&
          args.every((a) => /^[a-z_]\w*$/.test(a)) &&
          new Set(args).size === args.length
        ) {
          const owner = blocks.map((block) => block.name).join('::');
          site = found.length;
          found.push({
            names: args,
            entry: header.lastIndex,
            ...(owner ? { owner } : {}),
            binding: {
              name,
              line,
              parameters: [...(owner ? ['json' as const] : []), ...args.map(() => 'json' as const)],
              signature: (owner ? owner + '#' : '') + name + '(' + args.join(',') + ')',
            },
          });
        }
      }
      open({ kind: 'def', ...(site === undefined ? {} : { site }) });
    } else if (keyword && (t === 'class' || t === 'module')) {
      constant.lastIndex = token.index;
      const name = constant.exec(code)?.[1];
      open({ kind: name ? t : 'other', ...(name ? { name } : {}) });
      loopDo = false;
    } else if (keyword && ['begin', 'case', 'for', 'do', 'if', 'unless', 'while', 'until'].includes(t)) {
      // Suffix conditionals do not open blocks. A loop's optional "do" and
      // its keyword share one "end".
      if (t === 'do' && loopDo) loopDo = false;
      else if (
        !['if', 'unless', 'while', 'until'].includes(t) ||
        ['', '=', '(', '[', '{', ',', 'return', 'then', 'else'].includes(previous)
      ) {
        open({ kind: 'other' });
        loopDo = ['for', 'while', 'until'].includes(t);
      }
    } else if (keyword) {
      // The probe calls the method again from its own first line: a block given
      // to it, `super` and a rescue of the whole method would not behave the same.
      const inside = blocks.findLast((block) => block.kind === 'def');
      const whole = blocks.at(-1)?.kind === 'def' && (t === 'rescue' || t === 'ensure');
      if (
        inside?.site !== undefined &&
        (whole || ['yield', 'super', 'block_given?', 'binding'].includes(t))
      )
        refused.add(inside.site);
    }
    previous = t;
  }
  return stack.length ? [] : found.filter((s, i) => !refused.has(i) && !ambiguous.has(s.binding.name));
}

function emit(site: RubySite, mode: ProbeMode) {
  const record = mode === 'record';
  const owner = site.owner ? '::' + site.owner : '::Object';
  const all = [...(site.owner ? ['self'] : []), ...site.names];
  const rest = site.owner ? '__fa_probe_args[1..]' : '__fa_probe_args';
  // Re-enter the actual top-level method with the same receiver. This keeps
  // explicit returns and implicit last expressions intact. A method-level
  // ensure or rescue would also run on the outer frame, so decline those.
  return `
  unless (defined?($__fa_probe_busy) && $__fa_probe_busy)${record ? ' || block_given? || (defined?($__fa_probe_count) && $__fa_probe_count >= 16)' : ''}
    $__fa_probe_busy = true
    begin
      ::Kernel.require 'json'
      __fa_probe_call = ${owner}.instance_method(__method__)
      __fa_probe_encode = ::Kernel.lambda do |values, before|
        ::Kernel.catch(:__fa_probe_skip) do |; seen, ids, budget, klass, copy, core, named, vars, read|
          seen = {}.compare_by_identity
          ids = {}.compare_by_identity
          budget = before ? 2097152 : 8388608
          klass = ::Object.instance_method(:class)
          named = ::Module.instance_method(:name)
          vars = ::Object.instance_method(:instance_variables)
          read = ::Object.instance_method(:instance_variable_get)
          core = [::String, ::Array, ::Hash, ::Numeric, ::IO, ::Proc, ::Method, ::UnboundMethod, ::Thread, ::Exception, ::Module, ::Range, ::Regexp, ::Time, ::Symbol, ::Enumerator, ::Binding, ::Dir, ::Random, ::MatchData]
          copy = ::Kernel.lambda do |v, depth; type, out, up|
            budget -= 1
            ::Kernel.throw :__fa_probe_skip if depth >= 16 || budget < 0
            type = klass.bind_call(v)
            if type == ::Integer
              if v.abs > 9007199254740991
                ::Kernel.throw :__fa_probe_skip if before
                v.to_s
              else
                v
              end
            elsif type == ::Float
              ::Kernel.throw :__fa_probe_skip unless v.finite?
              v
            elsif type == ::NilClass || type == ::TrueClass || type == ::FalseClass
              v
            elsif type == ::Symbol
              { '__fa' => 'sym', 'v' => copy.call(v.to_s, depth + 1) }
            elsif ids.key?(v)
              # The same object met again is the same object when it is built again.
              { '__fa' => 'ref', 'id' => ids[v] }
            else
              ::Kernel.throw :__fa_probe_skip if seen.key?(v)
              seen[v] = true
              if type == ::String
                budget -= v.bytesize
                ::Kernel.throw :__fa_probe_skip if budget < 0 || !v.valid_encoding? || !(v.ascii_only? || v.encoding == ::Encoding::UTF_8)
                out = ::String.new(v)
              elsif type == ::Array
                ::Kernel.throw :__fa_probe_skip if v.length > budget || v.length > 300000
                out = v.map { |item| copy.call(item, depth + 1) }
              elsif type == ::Hash
                # A hash with its own default or its own idea of equal keys is not its pairs alone.
                ::Kernel.throw :__fa_probe_skip if v.length > 300000 || v.default_proc || !v.default.nil? || v.compare_by_identity?
                out = { '__fa' => 'hash', 'pairs' => v.map { |k, item| [copy.call(k, depth + 1), copy.call(item, depth + 1)] } }
              elsif defined?(::Set) && type == ::Set
                ::Kernel.throw :__fa_probe_skip if v.size > 300000
                out = { '__fa' => 'set', 'items' => v.map { |item| copy.call(item, depth + 1) } }
              else
                # An object of the program: its class by name and what it holds.
                up = type
                until up == ::Object || up == ::Struct
                  ::Kernel.throw :__fa_probe_skip if up.nil? || up == ::BasicObject || core.include?(up)
                  up = up.superclass
                end
                ::Kernel.throw :__fa_probe_skip unless named.bind_call(type) && !type.singleton_class?
                ids[v] = ids.size + 1
                if up == ::Struct
                  ::Kernel.throw :__fa_probe_skip unless vars.bind_call(v).empty?
                  out = { '__fa' => 'struct', 'id' => ids[v], 'class' => named.bind_call(type), 'values' => type.members.map { |m| copy.call(v[m], depth + 1) } }
                else
                  out = { '__fa' => 'obj', 'id' => ids[v], 'class' => named.bind_call(type), 'vars' => vars.bind_call(v).map { |n| [n.to_s, copy.call(read.bind_call(v, n), depth + 1)] } }
                end
              end
              seen.delete(v) unless before && (type != ::String || !v.frozen?)
              out
            end
          end
          ::JSON.generate(copy.call(values,0))
        end
      end
      __fa_probe_write = ::Kernel.lambda do |row|
        ::File.open(::ENV.fetch('FAST_ANYTHING_OUTPUT'), 'ab') do |f|
          f.flock(::File::LOCK_EX)
          if f.size + row.bytesize + 1 <= ${record ? 8388608 : 33554432}
            f.write(row + "\\n")
          else
            ${record ? '$__fa_probe_count = 16' : '::Kernel.exit(86)'}
          end
        end
      end
      ${
        record
          ? `
      __fa_probe_args = [${all.join(',')}]
      __fa_probe_before = __fa_probe_encode.call(__fa_probe_args, true)
      if __fa_probe_before && __fa_probe_before.bytesize <= 2097152
        __fa_probe_start = ::Process.clock_gettime(::Process::CLOCK_MONOTONIC, :nanosecond)
        __fa_probe_value = __fa_probe_call.bind(self).call(*${rest})
        __fa_probe_ns = ::Process.clock_gettime(::Process::CLOCK_MONOTONIC, :nanosecond) - __fa_probe_start
        __fa_probe_after = __fa_probe_encode.call(__fa_probe_args, false)
        __fa_probe_return = __fa_probe_encode.call(__fa_probe_value, false)
        if __fa_probe_after && __fa_probe_return
          __fa_probe_write.call('{"args":' + __fa_probe_before + ',"after":' + __fa_probe_after + ',"value":' + __fa_probe_return + ',"ns":' + __fa_probe_ns.to_s + '}')
          $__fa_probe_count ||= 0
          $__fa_probe_count += 1
        end
        return __fa_probe_value
      end`
          : `
      __fa_probe_write_var = ::Object.instance_method(:instance_variable_set)
      # Builds a value again from what the recording wrote.
      __fa_probe_made = {}
      __fa_probe_revive = ::Kernel.lambda do |v; made, type|
        if v.instance_of?(::Array)
          v.map { |item| __fa_probe_revive.call(item) }
        elsif v.instance_of?(::Hash)
          case v['__fa']
          when 'ref'
            ::Kernel.exit(86) unless __fa_probe_made.key?(v['id'])
            __fa_probe_made[v['id']]
          when 'sym'
            v.fetch('v').to_sym
          when 'hash'
            made = {}
            v.fetch('pairs').each do |k, item|
              k = __fa_probe_revive.call(k)
              ::Kernel.exit(86) if made.key?(k)
              made[k] = __fa_probe_revive.call(item)
            end
            made
          when 'set'
            ::Set.new(v.fetch('items').map { |item| __fa_probe_revive.call(item) })
          when 'struct'
            type = ::Object.const_get(v.fetch('class'))
            ::Kernel.exit(86) unless type.is_a?(::Class) && type < ::Struct && type.members.length == v.fetch('values').length
            ::Kernel.exit(86) if !v['id'].is_a?(::Integer) || __fa_probe_made.key?(v['id'])
            made = __fa_probe_made[v['id']] = type.allocate
            type.members.each_with_index { |m, i| made[m] = __fa_probe_revive.call(v['values'][i]) }
            made
          when 'obj'
            type = ::Object.const_get(v.fetch('class'))
            ::Kernel.exit(86) if !type.is_a?(::Class) || !v['id'].is_a?(::Integer) || __fa_probe_made.key?(v['id'])
            made = __fa_probe_made[v['id']] = type.allocate
            v.fetch('vars').each { |n, item| __fa_probe_write_var.bind_call(made, n, __fa_probe_revive.call(item)) }
            made
          else
            ::Kernel.exit(86)
          end
        else
          v
        end
      end
      # JSON 3 removed create_additions. Keep object creation disabled on older parsers.
      __fa_probe_options = { max_nesting: 64 }
      __fa_probe_options[:create_additions] = false if ::JSON::VERSION.to_i < 3
      __fa_probe_file = ::File.open(::ENV.fetch('FAST_ANYTHING_INPUT'), 'rb')
      __fa_probe_file.each_line do |line|
        ::Kernel.exit(86) if line.chomp.bytesize > 2097152
        begin
          __fa_probe_made.clear
          __fa_probe_args = __fa_probe_revive.call(::JSON.parse(line, **__fa_probe_options))
        rescue ::StandardError
          ::Kernel.exit(86)
        end
        ::Kernel.exit(86) unless __fa_probe_args.instance_of?(::Array) && __fa_probe_args.length == ${all.length} && __fa_probe_encode.call(__fa_probe_args, true)
        ::Kernel.exit(86) unless ${site.owner ? `__fa_probe_args[0].is_a?(${owner})` : 'true'}
        __fa_probe_value = __fa_probe_call.bind(${site.owner ? '__fa_probe_args[0]' : 'self'}).call(*${rest})
        __fa_probe_after = __fa_probe_encode.call(__fa_probe_args, false)
        __fa_probe_return = __fa_probe_encode.call(__fa_probe_value, false)
        ::Kernel.exit(86) unless __fa_probe_after && __fa_probe_return
        __fa_probe_write.call('{"after":' + __fa_probe_after + ',"value":' + __fa_probe_return + '}')
      end
      __fa_probe_file.close
      ::Kernel.exit(0)`
      }
    ensure
      $__fa_probe_busy = false
    end
  end`;
}

export const ruby = scriptAdapter('ruby', rubySites, emit);
