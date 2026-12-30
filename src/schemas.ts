import { z } from 'zod';

// What comes from outside and is read only by some commands. Reach it through lazy.ts: loading the
// schema library takes longer than everything `status` or `history` does.
const target = z.strictObject({
  language: z.string().regex(/^[a-z][a-z0-9+-]*$/),
  tool: z.string().regex(/^[\w+.-]+$/),
  extension: z.string().regex(/^\w+$/),
  reason: z.string().min(1).max(400),
  manual: z.boolean().optional(),
});
export type Target = z.infer<typeof target>;
export const targets = z.array(target).max(32);

// The model can rank an allow-list. It cannot change the gate, add commands or widen scope.
export const recommendation = z.strictObject({
  strategy: z.string().min(1),
  reason: z.string().trim().min(4).max(700),
});

export const profile = z
  .array(
    z.object({
      name: z.string().min(1).max(1000),
      file: z.string().min(1),
      line: z.number().int().nonnegative().default(1),
      calls: z.number().int().nonnegative().nullable().default(null),
      self: z.number().nonnegative(),
      total: z.number().nonnegative().optional(),
      share: z.number().min(0).optional(),
      portable: z.boolean().default(false),
      // Little time of its own and much spread below it: listed for that.
      spans: z.boolean().optional(),
      lines: z
        .array(z.tuple([z.number().int().nonnegative(), z.number().min(0)]))
        .max(40)
        .nullish(),
      // From the code map, for the languages it reads: slow patterns in the function's body.
      smells: z
        .array(
          z.object({ kind: z.string().max(64), line: z.number().int().nonnegative(), detail: z.string() }),
        )
        .max(8)
        .optional(),
    }),
  )
  .max(5000);
