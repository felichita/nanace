// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { api, type Context } from "../lib/api";
import { PageView } from "./PageView";

const PAGE: Context = {
  id: "page-1",
  org_id: "org-1",
  team_id: "team-1",
  title: "Deploy Guide",
  content: "Body",
  tags: ["ops"],
  created_by: "user-1",
  created_at: "2026-10-01T00:00:00Z",
  updated_at: "2026-10-02T00:00:00Z",
} as Context;

const { workspace, editor } = vi.hoisted(() => {
  // jsdom has no matchMedia; lib/layout reads it at import time.
  window.matchMedia = () => ({ matches: false, addEventListener() {}, removeEventListener() {} }) as never;
  const team = { id: "team-1", slug: "ops", name: "Ops", my_role: "writer" };
  return {
    /** What the stub editor was given and what it serializes to. */
    editor: { loaded: "", markdown: "Body", change: () => {} },
    workspace: {
      org: { id: "org-1" },
      team: (id: string) => (id === team.id ? team : undefined),
      pageByTitle: () => undefined,
      refreshPages: () => {},
    },
  };
});

vi.mock("../lib/workspace", () => ({ useWorkspace: () => workspace }));
vi.mock("../lib/api", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../lib/api")>()),
  api: { context: vi.fn(), links: vi.fn(), updateContext: vi.fn() },
}));
// The real editor needs a browser layout; the stub serializes to `editor.markdown`.
vi.mock("../editor/schema", async () => ({
  blocksToMarkdown: () => editor.markdown,
  PageLinkContext: (await import("react")).createContext(null),
}));
vi.mock("../editor/PageEditor", async () => {
  const { useEffect } = await import("react");
  return {
    PageEditor: (props: { markdown: string; onChange: () => void; onReady: (editor: unknown) => void }) => {
      const { onReady } = props;
      editor.loaded = props.markdown;
      editor.change = props.onChange;
      useEffect(() => onReady({ focus: () => {} }), [onReady]);
      return null;
    },
  };
});

describe("PageView", () => {
  let root: Root;
  let client: QueryClient;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    editor.markdown = "Body";
    vi.mocked(api.links).mockResolvedValue({ outgoing: [], backlinks: [], related: [] });
    vi.mocked(api.updateContext).mockImplementation(async (_org, _id, input) => ({
      ...PAGE,
      ...input,
      updated_at: "2026-10-03T00:00:00Z",
    }));
    client = new QueryClient();
    // A page opened before is already cached, so the first render has its data.
    client.setQueryData(["page", "org-1", PAGE.id], PAGE);
    root = createRoot(document.body.appendChild(document.createElement("div")));
  });

  afterEach(() => {
    act(() => root.unmount());
    document.body.innerHTML = "";
    vi.clearAllMocks();
  });

  const render = async () => {
    await act(async () =>
      root.render(
        <StrictMode>
          <QueryClientProvider client={client}>
            <PageView id={PAGE.id} />
          </QueryClientProvider>
        </StrictMode>,
      ),
    );
  };

  it("does not save when a cached page is opened", async () => {
    await render();
    expect(document.querySelector("textarea")?.value).toBe("Deploy Guide");

    await act(async () => root.unmount());
    expect(api.updateContext).not.toHaveBeenCalled();
  });

  it("does not save a page the editor only reformats", async () => {
    client.setQueryData(["page", "org-1", PAGE.id], { ...PAGE, content: "- one\n- two" });
    editor.markdown = "* one\n* two\n";
    await render();

    await act(async () => root.unmount());
    expect(api.updateContext).not.toHaveBeenCalled();
  });

  it("keeps the stored content when only the title changes", async () => {
    client.setQueryData(["page", "org-1", PAGE.id], { ...PAGE, content: "- one\n- two" });
    editor.markdown = "* one\n* two\n";
    await render();
    const input = document.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "Deploy Runbook");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });

    await act(async () => root.unmount());
    expect(vi.mocked(api.updateContext).mock.calls[0][2]).toMatchObject({ content: "- one\n- two" });
  });

  it("keeps front matter out of the editor and saves it unchanged", async () => {
    const frontMatter = "---\ntitle: x\ntags: [a, b]\n---\n\n";
    client.setQueryData(["page", "org-1", PAGE.id], { ...PAGE, content: `${frontMatter}Body` });
    await render();
    expect(editor.loaded).toBe("Body");
    expect(document.body.textContent).toContain("tags: [a, b]");

    editor.markdown = "Edited\n";
    await act(async () => editor.change());
    await act(async () => root.unmount());
    expect(vi.mocked(api.updateContext).mock.calls[0][2]).toMatchObject({ content: `${frontMatter}Edited\n` });
  });

  it("saves an edited title when leaving the page", async () => {
    await render();
    const input = document.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, "Deploy Runbook");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });

    await act(async () => root.unmount());
    expect(api.updateContext).toHaveBeenCalledTimes(1);
    expect(vi.mocked(api.updateContext).mock.calls[0][2]).toMatchObject({ title: "Deploy Runbook", tags: ["ops"] });
  });

  it("shows a Wiki: page read-only to a writer", async () => {
    client.setQueryData(["page", "org-1", PAGE.id], { ...PAGE, title: "Wiki: Index" });
    await render();
    expect(document.querySelector("textarea")?.readOnly).toBe(true);
    expect(document.body.textContent).toContain("Edited only by the teamspace owner");

    await act(async () => root.unmount());
    expect(api.updateContext).not.toHaveBeenCalled();
  });

  it("does not send a rename into a protected title by a writer", async () => {
    await render();
    const input = document.querySelector("textarea")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(input, " wiki : Runbook");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });

    await act(async () => root.unmount());
    expect(api.updateContext).not.toHaveBeenCalled();
  });
});
