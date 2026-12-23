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
let stale = false;
const calls: string[] = [];
/** Each restore's If-Match. */
const matches: (string | undefined)[] = [];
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
          return { versions, supported, keeper, etag: '"now"' };
        if (method === "POST") {
          matches.push(meta?.headers?.["if-match"]);
          if (stale && meta?.headers?.["if-match"])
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
  stale = false;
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

it("asks again when the file may have changed, then restores over it", async () => {
  await show();
  stale = true;
  sure = false;
  // (The first question is answered yes below, the second no.)
  const { confirmDialog } = await import("$lib/dialogs.svelte");
  vi.mocked(confirmDialog).mockResolvedValueOnce(true);
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(vi.mocked(confirmDialog)).toHaveBeenCalledTimes(2),
  );
  await settle();
  expect(matches).toEqual(['"now"']);
  expect(vi.mocked(confirmDialog).mock.calls[1][0].title).toBe(
    "The file may have changed",
  );
  sure = true;
  btn(items()[1], "Restore this version").click();
  await vi.waitFor(() =>
    expect(toasts.list.at(-1)?.text).toBe("Version restored."),
  );
  expect(matches).toEqual(['"now"', '"now"', undefined]);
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
