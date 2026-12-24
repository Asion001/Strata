// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { flushSync, mount, tick, unmount } from "svelte";

type V = {
  id: string;
  source: "strata" | "snapshot" | "s3";
  label: string | null;
  size: number;
  mtime: string;
  created_at: string;
  etag: string;
};
let versions: V[];
let supported = true;
let keeper: string | null = "strata";
let sure = true;
let fail: string | null = null;
/** Restores with only an If-Match fail (the storage can't tell). */
let stale = false;
/** The file's ETag, as the list gives it. */
let etagNow = '"now"';
/** The file's content, as GET /api/files/content serves it. */
let content = new TextEncoder().encode("abc");
const calls: string[] = [];
/** Each restore's If-Match and X-Strata-Base-Hash. */
const matches: (string | undefined)[] = [];
const hashes: (string | undefined)[] = [];
vi.mock("$lib/api", () => {
  class ApiError extends Error {
    constructor(
      public status: number,
      message: string,
    ) {
      super(message);
    }
  }
  return {
    ApiError,
    enc: encodeURIComponent,
    api: vi.fn(
      async (
        method: string,
        url: string,
        _body?: unknown,
        meta?: { headers?: Record<string, string> },
      ) => {
        calls.push(`${method} ${url}`);
        if (fail && url.includes(fail)) throw new Error("no server");
        if (method === "GET")
          return { versions, supported, keeper, etag: etagNow };
        if (method === "POST") {
          const h = meta?.headers ?? {};
          matches.push(h["if-match"]);
          hashes.push(h["x-strata-base-hash"]);
          if (
            h["if-match"] &&
            (h["if-match"] !== etagNow || (stale && !h["x-strata-base-hash"]))
          )
            throw new ApiError(412, "the file was changed by someone else");
        }
        const id = decodeURIComponent(url.split("/")[4].split("?")[0]);
        if (method === "DELETE") versions = versions.filter((v) => v.id !== id);
        if (method === "POST")
          versions = [
            {
              id: "9",
              source: "strata",
              label: null,
              size: 1,
              mtime: "2026-12-23T08:00:00Z",
              created_at: "2026-12-23T09:00:00Z",
              etag: '"n"',
            },
            ...versions,
          ];
        return {};
      },
    ),
  };
});
vi.mock("$lib/dialogs.svelte", () => ({
  confirmDialog: vi.fn(async () => sure),
}));
vi.mock("$lib/components/ui/Toaster.svelte", () => ({ default: () => {} }));

import VersionsTab from "./VersionsTab.svelte";
import { confirmDialog } from "$lib/dialogs.svelte";
import { toasts } from "$lib/toast.svelte";

let target: HTMLElement;
let comp: ReturnType<typeof mount> | null = null;
const settle = async () => {
  for (let i = 0; i < 5; i++) await tick();
  flushSync();
};
const show = async (path = "Docs/a b.txt") => {
  comp = mount(VersionsTab, { target, props: { path, etag: '"e"' } });
  await vi.waitFor(() =>
    expect(target.querySelector("li, p:not(:empty)")?.textContent).not.toBe(
      "Loading…",
    ),
  );
  await settle();
};
const items = () => [...target.querySelectorAll("li")];
const btn = (li: Element, label: string) =>
  li.querySelector<HTMLElement>(`[aria-label="${label}"]`)!;

beforeEach(() => {
  target = document.body.appendChild(document.createElement("div"));
  calls.length = 0;
  matches.length = 0;
  hashes.length = 0;
  stale = false;
  etagNow = '"now"';
  content = new TextEncoder().encode("abc");
  vi.stubGlobal(
    "fetch",
    async () =>
      new Response(content, {
        headers: { etag: etagNow, "content-length": String(content.length) },
      }),
  );
  vi.clearAllMocks();
  toasts.list.splice(0);
  sure = true;
  supported = true;
  keeper = "strata";
  fail = null;
  versions = [
    {
      id: "2",
      source: "strata",
      label: null,
      size: 2048,
      mtime: "2026-12-22T10:00:00Z",
      created_at: "2026-12-22T11:00:00Z",
      etag: '"b"',
    },
    {
      id: "1",
      source: "strata",
      label: null,
      size: 10,
      mtime: "2026-12-01T10:00:00Z",
      created_at: "2026-12-02T11:00:00Z",
      etag: '"a"',
    },
  ];
});
afterEach(() => {
  if (comp) unmount(comp);
  comp = null;
  target.remove();
});

it("lists versions newest first, with a download link for each", async () => {
  await show();
  expect(calls).toEqual(["GET /api/files/versions?path=Docs%2Fa%20b.txt"]);
  expect(items()).toHaveLength(2);
  expect(items()[0].textContent).toContain("2.0 KB");
  expect(btn(items()[1], "Download this version").getAttribute("href")).toBe(
    "/api/files/versions/1/content?path=Docs%2Fa%20b.txt&download=1",
  );
});

it("restores after asking, and the list shows the replaced content", async () => {
  await show();
  sure = false;
  btn(items()[1], "Restore this version").click();
  await settle();
  expect(calls.filter((c) => c.startsWith("POST"))).toEqual([]);
  sure = true;
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() => expect(items()).toHaveLength(3));
  expect(calls).toContain(
    "POST /api/files/versions/1/restore?path=Docs%2Fa%20b.txt",
  );
  // Only over the version the list was loaded with.
  expect(matches).toEqual(['"now"']);
  expect(toasts.list.at(-1)?.text).toBe("Version restored.");
});

it("compares by content where the storage can't tell, without asking", async () => {
  await show();
  stale = true;
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe("Version restored."),
  );
  expect(matches).toEqual(['"now"', '"now"']);
  // BLAKE3 of "abc".
  expect(hashes).toEqual([
    undefined,
    "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85",
  ]);
  expect(vi.mocked(confirmDialog)).toHaveBeenCalledTimes(1);
});

it("asks before restoring over a file that changed since the list loaded", async () => {
  await show();
  etagNow = '"newer"';
  sure = false;
  vi.mocked(confirmDialog).mockResolvedValueOnce(true);
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(vi.mocked(confirmDialog)).toHaveBeenCalledTimes(2),
  );
  await settle();
  expect(vi.mocked(confirmDialog).mock.calls[1][0].title).toBe(
    "The file changed",
  );
  expect(matches).toEqual(['"now"']);
  // Yes this time: over its new content, still checked.
  vi.mocked(confirmDialog).mockResolvedValueOnce(true);
  vi.mocked(confirmDialog).mockResolvedValueOnce(true);
  etagNow = '"newest"';
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe("Version restored."),
  );
  expect(matches).toEqual(['"now"', '"newer"', '"newest"']);
  expect(hashes.at(-1)).toMatch(/^[0-9a-f]{64}$/);
});

it("restores a big file the storage can't check only when told to", async () => {
  await show();
  stale = true;
  content = new Uint8Array(5 * 1024 * 1024 + 1);
  sure = false;
  vi.mocked(confirmDialog).mockResolvedValueOnce(true);
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(vi.mocked(confirmDialog)).toHaveBeenCalledTimes(2),
  );
  await settle();
  expect(vi.mocked(confirmDialog).mock.calls[1][0].title).toBe(
    "Restore without checking?",
  );
  // (By version once more first: refused here too.)
  expect(matches).toEqual(['"now"', '"now"']);
  sure = true;
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe("Version restored."),
  );
  expect(matches).toEqual(['"now"', '"now"', '"now"', '"now"', undefined]);
});

it("restores a big file by version where the storage can tell", async () => {
  await show();
  content = new Uint8Array(5 * 1024 * 1024 + 1);
  etagNow = '"newer"';
  // (Asked once: the file changed since the list loaded.)
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe("Version restored."),
  );
  expect(matches).toEqual(['"now"', '"newer"']);
  expect(hashes).toEqual([undefined, undefined]);
});

it("doesn't restore a big file unchecked once it changed again", async () => {
  await show();
  stale = true;
  content = new Uint8Array(5 * 1024 * 1024 + 1);
  const { api } = await import("$lib/api");
  // The retry by version is refused because it changed meanwhile.
  const real = vi.mocked(api).getMockImplementation()!;
  let posts = 0;
  vi.mocked(api).mockImplementation(async (method, url, body, meta) => {
    if (method === "POST" && ++posts === 2) etagNow = '"edited"';
    return real(method, url, body, meta);
  });
  try {
    btn(items()[1], "Restore this version").click();
    await vi.waitFor(() =>
      expect(toasts.list.at(-1)?.text).toBe(
        "the file keeps changing; look at it and try again",
      ),
    );
    expect(matches).toEqual(['"now"', '"now"']);
    expect(vi.mocked(confirmDialog)).toHaveBeenCalledTimes(1);
  } finally {
    vi.mocked(api).mockImplementation(real);
  }
});

it("doesn't restore when the file keeps changing or can't be read", async () => {
  await show();
  stale = true;
  vi.stubGlobal(
    "fetch",
    async () =>
      new Response("x", {
        headers: { etag: '"other"', "content-length": "1" },
      }),
  );
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe(
      "the file keeps changing; look at it and try again",
    ),
  );
  vi.stubGlobal("fetch", async () => new Response("no", { status: 409 }));
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe(
      "couldn’t read the file to compare it; try again",
    ),
  );
  expect(matches).toEqual(['"now"', '"now"']);
});

it("deletes after asking", async () => {
  await show();
  btn(items()[0], "Delete this version").click();
  await vi.waitFor(() => expect(items()).toHaveLength(1));
  expect(calls).toContain("DELETE /api/files/versions/2?path=Docs%2Fa%20b.txt");
});

it("says when there are none, when the storage keeps none, and when loading fails", async () => {
  versions = [];
  await show();
  expect(target.textContent).toContain("No earlier versions yet");
  unmount(comp!);
  supported = false;
  await show();
  expect(target.textContent).toContain("keeps no earlier versions");
  unmount(comp!);
  fail = "versions?";
  comp = mount(VersionsTab, { target, props: { path: "x", etag: null } });
  await vi.waitFor(() => expect(toasts.list.length).toBe(1));
  await settle();
  expect(target.textContent).toContain("No earlier versions yet");
});

it("shows a failed restore or delete and reloads", async () => {
  await show();
  fail = "/restore";
  btn(items()[0], "Restore this version").click();
  await vi.waitFor(() => expect(toasts.list.length).toBe(1));
  fail = "/versions/2?";
  btn(items()[0], "Delete this version").click();
  await vi.waitFor(() => expect(toasts.list.length).toBe(2));
  await settle();
  expect(items()).toHaveLength(2);
});

it("shows snapshots and S3 versions by their source, without a delete button", async () => {
  keeper = "snapshot";
  versions = [
    {
      id: "snap:daily 2026/12/01",
      source: "snapshot",
      label: "daily 2026/12/01",
      size: 5,
      mtime: "2026-12-01T10:00:00Z",
      created_at: "2026-12-01T12:00:00Z",
      etag: '"s"',
    },
    {
      id: "s3:v1",
      source: "s3",
      label: null,
      size: 6,
      mtime: "2026-11-01T10:00:00Z",
      created_at: "2026-11-01T10:00:00Z",
      etag: '"t"',
    },
  ];
  await show();
  expect(items()[0].textContent).toContain("snapshot daily 2026/12/01 · taken");
  expect(items()[1].textContent).toContain("S3 version · replaced");
  expect(
    items().map((li) => li.querySelector('[aria-label="Delete this version"]')),
  ).toEqual([null, null]);
  // Ids with spaces and slashes stay one path segment.
  expect(btn(items()[0], "Download this version").getAttribute("href")).toBe(
    "/api/files/versions/snap%3Adaily%202026%2F12%2F01/content?path=Docs%2Fa%20b.txt&download=1",
  );
  btn(items()[0], "Restore this version").click();
  await vi.waitFor(() =>
    expect(calls).toContain(
      "POST /api/files/versions/snap%3Adaily%202026%2F12%2F01/restore?path=Docs%2Fa%20b.txt",
    ),
  );
});

it("says when no snapshot or bucket version holds an earlier one", async () => {
  versions = [];
  keeper = "snapshot";
  await show();
  expect(target.textContent).toContain("No snapshot holds an earlier version");
  unmount(comp!);
  keeper = "s3";
  await show();
  expect(target.textContent).toContain("The bucket keeps no earlier versions");
});
