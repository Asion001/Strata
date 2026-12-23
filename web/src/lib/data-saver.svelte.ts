// Data saver: on a metered or slow connection, fetch only what is on
// screen. A per-device choice: Auto (the default) follows what the browser
// says about the connection (Save-Data, or a 2G/3G effective type), On and
// Off are fixed.
export type SaverChoice = 'auto' | 'on' | 'off';

const KEY = 'strata.dataSaver';

type Connection = EventTarget & { saveData?: boolean; effectiveType?: string };

/** Whether a connection asks for data saving. */
export function slowOrMetered(c: Connection | undefined): boolean {
  if (!c) return false;
  return c.saveData === true || ['slow-2g', '2g', '3g'].includes(c.effectiveType ?? '');
}

function connection(): Connection | undefined {
  return typeof navigator === 'undefined' ? undefined : (navigator as Navigator & { connection?: Connection }).connection;
}

function stored(): SaverChoice {
  try {
    const v = localStorage.getItem(KEY);
    return v === 'on' || v === 'off' ? v : 'auto';
  } catch {
    return 'auto';
  }
}

class DataSaver {
  choice = $state<SaverChoice>(stored());
  #auto = $state(slowOrMetered(connection()));

  constructor() {
    connection()?.addEventListener('change', () => (this.#auto = slowOrMetered(connection())));
  }

  /** Whether data saving is on now. */
  get on() {
    return this.choice === 'on' || (this.choice === 'auto' && this.#auto);
  }

  set(c: SaverChoice) {
    this.choice = c;
    try {
      if (c === 'auto') localStorage.removeItem(KEY);
      else localStorage.setItem(KEY, c);
    } catch {
      // (Private mode: just this session.)
    }
  }
}

export const dataSaver = new DataSaver();
