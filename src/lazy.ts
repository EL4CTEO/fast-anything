import { createRequire } from 'node:module';
import { idPattern, modes } from './meta.js';
import type { Options } from './model.js';

const load = createRequire(import.meta.url);
/** Schemas for files and answers from outside, loaded with the first one that is read. */
export const schemas = () => load('./schemas.js') as typeof import('./schemas.js');

/**
 * The common scan and saved-session commands need only plain string arguments,
 * booleans and the same ID pattern and modes the schema uses. Defer the full
 * schema to everything else, including every validation error.
 */
export function checked(input: Options): Options {
  if (input && Object.getPrototypeOf(input) === Object.prototype) {
    const copy = { ...input };
    const plain = Object.entries(copy).every(([key, value]) => {
      if (key === 'session' || key === 'attempt') return typeof value === 'string' && idPattern.test(value);
      if (key === 'mode') return modes.some((mode) => mode === value);
      if (key === 'quick' || key === 'whole' || key === 'noInfer') return typeof value === 'boolean';
      if (key !== 'argv' || !Array.isArray(value)) return false;
      // Copy as the schema does, and check holes as well as populated slots.
      const argv = [...value];
      if (!argv.every((arg) => typeof arg === 'string')) return false;
      copy.argv = argv;
      return true;
    });
    if (plain) return copy;
  }
  const { options } = load('./model.js') as typeof import('./model.js');
  return options.parse(input);
}
