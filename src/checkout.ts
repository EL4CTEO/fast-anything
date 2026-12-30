import { Worker, isMainThread, workerData, parentPort } from 'node:worker_threads';
import type { Progress, Session } from './model.js';
import { cargoCopy, type CheckoutIdentity, type CopyPurpose, Vault } from './workspace.js';

// File indexing and Git can block for seconds in large working trees. Keep the
// CLI event loop free to repaint, forward MCP progress and honor cancellation.
type Snapshot = Awaited<ReturnType<Vault['snapshot']>>;
type Request = {
  root: string;
  temporaryStore?: string;
  reserved?: string;
  useCargo?: boolean | 'scan';
  finish?: string;
  recover?: Snapshot['loan'];
  clone?: {
    session: Pick<Session, 'id' | 'commit' | 'modules'> & { cargo?: boolean };
    dest: string;
    purpose: CopyPurpose;
    reserved?: CheckoutIdentity;
  };
};
if (!isMainThread && workerData?.type === 'checkout') {
  const request: Request = workerData.request;
  const vault = new Vault(request.root, request.temporaryStore);
  if (vault.root !== request.root)
    throw new Error('The project folder moved during checkout. Retry the scan.');
  const beforeLoan = () =>
    new Promise<void>((ready) => {
      parentPort!.once('message', () => ready());
      parentPort!.postMessage({ beforeLoan: true });
    });
  const result = request.finish
    ? vault.saveLibraries(request.finish, request.recover)
    : request.clone
      ? await vault.clone(
          request.clone.session,
          request.clone.dest,
          request.clone.purpose,
          request.clone.reserved,
        )
      : await vault.snapshot(
          (message) => parentPort!.postMessage({ message }),
          request.reserved,
          request.useCargo,
          beforeLoan,
        );
  parentPort!.postMessage({ result });
}

function run<T>(request: Request, progress: Progress, signal?: AbortSignal) {
  signal?.throwIfAborted();
  return new Promise<T>((resolve, reject) => {
    const worker = new Worker(new URL('./checkout.js', import.meta.url), {
      workerData: { type: 'checkout', request },
      execArgv: [],
    });
    let response: { result: T } | undefined;
    let transferring = false;
    let failure: Error | undefined;
    const stop = () => {
      if (!transferring) void worker.terminate();
    };
    signal?.addEventListener('abort', stop, { once: true });
    worker.on('message', (data) => {
      if (failure || (signal?.aborted && !transferring)) return;
      if (data.beforeLoan) {
        // All progress callbacks have succeeded. From here the worker can own
        // the only warm cache, so collect the loan even on cancellation.
        transferring = true;
        worker.postMessage(true);
      } else if ('message' in data) {
        try {
          progress(data.message);
        } catch (error) {
          failure =
            error instanceof Error ? error : new Error('Checkout progress failed.', { cause: error });
          stop();
        }
      } else {
        response = data;
      }
    });
    // Let the worker release open files before snapshot() removes its reserved folder.
    worker.once('error', (error) => {
      failure ??= error instanceof Error ? error : new Error('Checkout failed.', { cause: error });
    });
    worker.once('exit', (code) => {
      signal?.removeEventListener('abort', stop);
      if (signal?.aborted && !transferring) reject(new Error('Operation cancelled.'));
      else if (failure) reject(failure);
      else if (code !== 0 || !response) reject(new Error('The private checkout could not be created.'));
      else resolve(response.result);
    });
  });
}
export async function snapshot(
  vault: Vault,
  progress: Progress,
  signal?: AbortSignal,
  useCargo: boolean | 'scan' = true,
) {
  signal?.throwIfAborted();
  const reserved = vault.reserve();
  try {
    const taken = await run<Snapshot>(
      { root: vault.root, temporaryStore: vault.temporaryStore, reserved, useCargo },
      progress,
      signal,
    );
    if (signal?.aborted) {
      if (taken.loan) await saveLibraries(vault, taken, undefined, progress).catch(() => {});
      throw new Error('Operation cancelled.');
    }
    return taken;
  } catch (error) {
    // A locked file during cleanup must not hide the original checkout failure.
    await vault.discardPending(reserved).catch(() => {});
    throw error;
  }
}
export async function saveLibraries(
  vault: Vault,
  taken: Snapshot,
  scan: Session['scan'] | undefined,
  progress: Progress,
  signal?: AbortSignal,
) {
  if (!taken.cargo || (!scan?.cargoTarget && !taken.loan)) return;
  signal?.throwIfAborted();
  const start = performance.now();
  // Do not terminate a cache rotation partway through publication.
  await run<void>(
    {
      root: vault.root,
      temporaryStore: vault.temporaryStore,
      finish: taken.id,
      recover: scan?.cargoTarget ? undefined : taken.loan,
    },
    progress,
  );
  taken.loan = undefined;
  if (scan?.phases) scan.phases.analysisMs += Math.round(performance.now() - start);
  signal?.throwIfAborted();
}
export async function copy(
  vault: Vault,
  s: Parameters<Vault['clone']>[0],
  dest: string,
  progress: Progress,
  signal?: AbortSignal,
  purpose: CopyPurpose = 'build',
  reserved?: CheckoutIdentity,
) {
  const { id, commit, modules } = s;
  return run<ReturnType<Vault['clone']>>(
    {
      root: vault.root,
      temporaryStore: vault.temporaryStore,
      clone: { session: { id, commit, modules, cargo: cargoCopy(s) }, dest, purpose, reserved },
    },
    progress,
    signal,
  );
}
