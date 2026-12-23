// Who is signed in on this device, for the service worker, which has no
// localStorage. A small database of its own: WebKit can silently drop a
// Cache Storage record a page writes (issue #29), and the worker then kept
// no listings for the user who was signed in. (Not a store in the offline
// database: a new version of that would lock out tabs still on the old app.)

const DB = 'strata-user';
const STORE = 'user';

async function run<T>(mode: IDBTransactionMode, fn: (s: IDBObjectStore) => IDBRequest<T>): Promise<T> {
  const d = await new Promise<IDBDatabase>((resolve, reject) => {
    const req = indexedDB.open(DB, 1);
    req.onupgradeneeded = () => void req.result.createObjectStore(STORE);
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
  try {
    return await new Promise<T>((resolve, reject) => {
      const t = d.transaction(STORE, mode);
      const req = fn(t.objectStore(STORE));
      t.oncomplete = () => resolve(req.result);
      t.onabort = () => reject(t.error);
    });
  } finally {
    d.close();
  }
}

export const recordUser = (id: number) => run('readwrite', (s) => s.put(id, 'id'));
export const recordedUser = (): Promise<unknown> => run('readonly', (s) => s.get('id'));
export const forgetUser = () => run('readwrite', (s) => s.delete('id'));
