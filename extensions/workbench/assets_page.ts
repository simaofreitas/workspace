// The Assets page: the selected chat's screenshots, videos and linked pages, shared by every open copy of the sidebar.
import { div, h_flex, icon, image, openUrl, spinner, text, v_flex } from "sc";
import { loadAssets, thumbnail, type Asset, type Thumb } from "./assets";
import type { Brief } from "./brief";
import { program } from "./programs";

const FRESH_MS = 5 * 60_000;
const LINKS: Record<string, { icon: string; label: string }> = {
  artifact: { icon: "sparkles", label: "Artifact" },
  design: { icon: "palette", label: "Shared page" },
  loom: { icon: "media-play", label: "Loom video" },
};

export class Assets {
  private found = new Map<string, { assets: Asset[]; at: number; error: string }>();
  private thumbs = new Map<string, Thumb | "making" | "failed">();
  private reading = new Set<string>();

  constructor(private changed: () => void) {}

  async load(ref: string, brief: Brief, again = false) {
    const kept = this.found.get(ref);
    if (this.reading.has(ref) || (!again && kept && Date.now() - kept.at < FRESH_MS)) return;
    this.reading.add(ref);
    try {
      const assets = await loadAssets(program, brief);
      this.found.set(ref, { assets, at: Date.now(), error: "" });
      this.changed();
      for (const asset of assets) if (pictured(asset)) await this.thumb(asset);
    } catch (e) {
      this.found.set(ref, { assets: kept?.assets ?? [], at: Date.now(), error: e instanceof Error ? e.message : String(e) });
      console.log(`workbench: assets for ${ref}: ${e}`);
    }
    this.reading.delete(ref);
    this.changed();
  }

  private async thumb(asset: Asset) {
    if (this.thumbs.has(asset.url)) return;
    this.thumbs.set(asset.url, "making");
    this.changed();
    this.thumbs.set(asset.url, await thumbnail(program, asset).catch((e) => {
      console.log(`workbench: thumbnail for ${asset.url}: ${e}`);
      return "failed" as const;
    }));
    this.changed();
  }

  draw(ref: string | null, brief: Brief | null | undefined, width: number) {
    if (!ref) return blank("No pull request for this chat", "Its worktree has no linked issue or pull request");
    const found = this.found.get(ref);
    if (!found) return brief === undefined || this.reading.has(ref) ? v_flex().flex_1().items_center().justify_center().child(spinner()) : blank("Nothing to show yet");
    const { assets, error } = found;
    const room = Math.max(160, (width || 320) - 24);
    return v_flex().id(`assets:${ref}`).flex_1().min_h(0).overflow_y_scroll().px(12).pt(4).pb(16).gap(14).children([
      ...assets.map((asset) => this.asset(asset, room)),
      !assets.length && !error && quiet(brief?.pull_requests?.length ? "Its pull requests show no screenshots, videos or shared pages." : "There's no pull request yet."),
      error && text(`Couldn't read the pull requests: ${error}`).text_size(11).text_color("warning").line_clamp(3),
    ]);
  }

  private asset(asset: Asset, room: number) {
    const origin = [asset.pr, asset.from].filter(Boolean).join(" · ");
    const thumb = this.thumbs.get(asset.url);
    // A shared page shows its picture once there is one, and stays a link when the pipeline has none.
    if (!pictured(asset) || (asset.kind === "design" && typeof thumb !== "object")) {
      const { icon: name, label } = LINKS[asset.kind];
      return h_flex().id(`asset:${asset.url}`).gap(8).p(8).rounded(6).bg("surface").cursor_pointer().tooltip(asset.url)
        .on_click(() => openUrl(asset.url)).children([
          icon(name).w(14).h(14).flex_shrink_0().text_color("accent"),
          v_flex().flex_1().min_w(0).children([
            text(asset.label || titleOf(asset.url) || label).text_size(12.5).truncate(),
            text(`${label} · ${origin}`).text_size(11).text_color("faint").truncate(),
          ]),
          icon("external-link").w(12).h(12).flex_shrink_0().text_color("faint"),
        ]);
    }
    const video = asset.kind === "video";
    const page = asset.kind === "design";
    const shown = typeof thumb === "object" ? thumb : null;
    const height = shown ? Math.round((room * shown.height) / shown.width) : Math.round(room * 0.56);
    return v_flex().id(`asset:${asset.url}`).gap(4).cursor_pointer().tooltip(`${page ? "Open the page" : "Open on GitHub"}\n${asset.url}`).on_click(() => openUrl(asset.url)).children([
      div().relative().w(room).h(height).rounded(6).overflow_hidden().bg("surface").children([
        shown ? image(shown.path).w(room).h(height)
          : h_flex().size_full().items_center().justify_center().child(thumb === "failed"
            ? text(video ? "No preview. Click to watch it" : "No preview. Click to open it").text_size(11).text_color("faint")
            : spinner()),
        video && shown && h_flex().absolute().inset(0).items_center().justify_center().child(
          h_flex().w(40).h(40).rounded_full().bg("sidebar").opacity(0.85).items_center().justify_center()
            .child(icon("media-play").w(16).h(16).text_color("text"))),
      ]),
      text(asset.label || (page ? titleOf(asset.url) : video ? "Video" : "Screenshot")).text_size(12).line_clamp(2),
      text(page ? `Shared page · ${origin}` : origin).text_size(11).text_color("faint").truncate(),
    ]);
  }
}

const PAGE = /^https:\/\/productpipeline\.solea\.ai\/artifacts\/[a-z0-9-]+\/[a-z0-9][a-z0-9-]*\/?([?#].*)?$/;

function pictured(asset: Asset): boolean {
  return asset.kind === "image" || asset.kind === "video" || (asset.kind === "design" && PAGE.test(asset.url));
}

/** `…/artifacts/jan/sol-6184-appointment-everywhere/` reads as "sol-6184 appointment everywhere". */
function titleOf(url: string): string {
  const last = url.replace(/[?#].*$/, "").split("/").filter(Boolean).pop() ?? "";
  return decodeURIComponent(last).replace(/^(sol-\d+)-/i, "$1 ").replace(/-/g, " ");
}

function blank(title: string, why = "") {
  return v_flex().flex_1().items_center().justify_center().gap(8).p(20).children([
    icon("image-missing").w(16).h(16).text_color("faint"),
    text(title).text_size(12).text_color("muted").text_center(),
    why && text(why).text_size(11).text_color("faint").text_center(),
  ]);
}

function quiet(said: string) {
  return text(said).text_size(12).text_color("muted");
}
