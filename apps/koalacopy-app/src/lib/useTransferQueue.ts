import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { cancelActiveJob, executeOffloadJob, isTauriRuntime, loadPersistentQueue, persistQueuedItems,
  claimPersistentJob, requeuePersistentJob, abandonPersistentJob, relocatePersistentJob } from "./api";
import { createTransferQueue } from "./transferQueue";
import type {
  TransferQueueActions,
  TransferQueueOptions,
  TransferQueueState,
} from "./transferQueue";

export type {
  QueueInput,
  TransferQueueItem,
  TransferQueueStatus,
  TransferQueueOptions,
} from "./transferQueue";
export type TransferQueueApi = TransferQueueState & TransferQueueActions;

/** One immutable configuration per source; all of its destinations stay in one native job. */
export function useTransferQueue(
  options: TransferQueueOptions = {},
): TransferQueueApi {
  const optionsRef = useRef(options);
  optionsRef.current = options;
  const [queue] = useState(() =>
    createTransferQueue(
      {
        execute: executeOffloadJob,
        cancel: cancelActiveJob,
        createId: () => crypto.randomUUID(),
        ...(isTauriRuntime() ? {
          load: loadPersistentQueue,
          persist: persistQueuedItems,
          claim: claimPersistentJob,
          requeue: requeuePersistentJob,
          abandon: abandonPersistentJob,
          relocate: relocatePersistentJob,
        } : {}),
      },
      () => optionsRef.current,
    ),
  );
  const state = useSyncExternalStore(
    queue.subscribe,
    queue.getSnapshot,
    queue.getSnapshot,
  );

  // Effect replay only detaches/re-attaches the same dispatcher. Native work is
  // started by its guarded microtask, never by a React state updater or render.
  useEffect(() => queue.attach(), [queue]);

  return {
    ...state,
    enqueue: queue.enqueue,
    cancel: queue.cancel,
    retry: queue.retry,
    abandon: queue.abandon,
    relocate: queue.relocate,
    reload: queue.reload,
    clearFinished: queue.clearFinished,
    pauseQueue: queue.pauseQueue,
    resumeQueue: queue.resumeQueue,
    invalidateSafety: queue.invalidateSafety,
  };
}
