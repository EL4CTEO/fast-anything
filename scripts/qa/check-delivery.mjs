#!/usr/bin/env node
import { createHash } from 'node:crypto';
import { createReadStream, readFileSync } from 'node:fs';

const usage = 'Usage: node scripts/qa/check-delivery.mjs FAST-DIFF.json SUBMITTED.diff';
const id = /^[a-z0-9-]{1,48}$/;
const implementations = new Set(['builtin', 'custom', 'editor']);
const verdicts = new Set(['keep', 'rejected', 'inconclusive']);

function readError(label, error) {
  return new Error(
    error.code === 'ENOENT' ? `The ${label} file is missing.` : `Could not read the ${label} file.`,
  );
}

function savedResponse(path) {
  let bytes;
  try {
    bytes = readFileSync(path);
  } catch (error) {
    throw readError('saved response', error);
  }
  try {
    return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes));
  } catch {
    throw new Error('The saved response must be valid UTF-8 JSON.');
  }
}

async function fileDigest(path) {
  const hash = createHash('sha256');
  try {
    for await (const chunk of createReadStream(path)) hash.update(chunk);
  } catch (error) {
    throw readError('submitted patch', error);
  }
  return hash.digest('hex');
}

const args = process.argv.slice(2);
let details = {};
try {
  if (args.length === 1 && args[0] === '--help') {
    console.log(usage);
  } else {
    if (args.length !== 2) throw new Error(usage);
    const [saved, submitted] = args;
    const view = savedResponse(saved);
    if (view?.schema !== 1 || view.action !== 'diff')
      throw new Error('Expected a schema-1 response from fast diff --json.');
    const { session, attempt, outcome } = view;
    if (typeof session !== 'string' || !id.test(session))
      throw new Error('The saved diff is missing a valid session ID.');
    details.session = session;
    if (typeof attempt?.id !== 'string' || !id.test(attempt.id))
      throw new Error('The saved diff is missing a valid attempt ID.');
    const verdict = attempt.result?.status;
    details = {
      session,
      attempt: attempt.id,
      implementation: implementations.has(attempt.implementation) ? attempt.implementation : 'unknown',
      ...(typeof outcome === 'string' ? { outcome } : {}),
      ...(verdicts.has(verdict) ? { verdict } : {}),
    };
    if (view.draftChanged) throw new Error('The saved response reports edits made after verification.');
    if (view.delivery) throw new Error('The saved response reports an interrupted apply or undo.');
    if (view.busy || !verdicts.has(verdict))
      throw new Error('The saved attempt has no completed verification result.');
    if (typeof attempt.patch !== 'string' || !/^[a-f0-9]{64}$/.test(attempt.patch))
      throw new Error('The saved attempt is missing a valid attempt.patch SHA-256.');
    if (typeof view.diff !== 'string' || !view.diff.length)
      throw new Error('The saved response is missing diff text.');
    const savedHash = createHash('sha256').update(view.diff, 'utf8').digest('hex');
    if (savedHash !== attempt.patch) throw new Error('The saved diff text does not match attempt.patch.');
    const submittedHash = await fileDigest(submitted);
    if (submittedHash !== attempt.patch) {
      details = { ...details, expectedSha256: attempt.patch, submittedSha256: submittedHash };
      throw new Error('The submitted patch bytes do not match the saved diff.');
    }
    const accepted =
      verdict === 'keep' &&
      view.winner === attempt.id &&
      (outcome === undefined || outcome === 'verified' || outcome === 'applied');
    console.log(
      JSON.stringify({ identity: 'match', ...details, accepted, patchSha256: attempt.patch }, null, 2),
    );
  }
} catch (error) {
  console.error(JSON.stringify({ ...details, reason: error.message }, null, 2));
  process.exitCode = 1;
}
