// What a change's pull requests show: screenshots, videos, artifacts and designs, found the way the pipeline's review
// page finds them (product-pipeline `briefing.media`), with thumbnails made on this computer.
import type { Brief } from "./brief";
import type { Exec } from "./pipeline";
import { graphql, output } from "./programs";

export type Kind = "image" | "video" | "artifact" | "design" | "loom";
export type Asset = { url: string; kind: Kind; label: string; pr: string; from: string };
/** A thumbnail in the extension's folder, with its size in pixels. */
export type Thumb = { path: string; width: number; height: number };

const PER_PULL = 8;
const IMAGE_TAG = /<img\b[^>]*\bsrc=["'](https:\/\/[^"']+)["']/gi;
const VIDEO_TAG = /<video\b[^>]*\bsrc=["'](https:\/\/[^"']+)["']/gi;
const IMAGE_MARKDOWN = /!\[[^\]]*\]\((https:\/\/[^)\s]+)\)/g;
const BARE_URL = /^\s*(https:\/\/\S+)\s*$/gm;
const ANY_URL = /https:\/\/[^\s)"'<>\]]+/g;
const NAMED = /\[([^\]]+)\]\((https:\/\/[^)\s]+)\)/g;
const ATTACHMENT = /^https:\/\/(github\.com\/user-attachments\/assets\/|private-user-images\.githubusercontent\.com\/)/;
const VIDEO_FILE = /\.(mp4|mov|webm)(\?|$)/i;
const IMAGE_FILE = /\.(png|jpe?g|gif|webp)(\?|$)/i;
const ARTIFACT = /^https:\/\/claude\.ai\/(code\/)?artifact\//;
const DESIGN = /^https:\/\/productpipeline\.solea\.ai\/(designs|artifacts)\//;
const LOOM = /^https:\/\/(www\.)?loom\.com\/(share|embed)\//;

/** The media a description or comment shows or links, in order, with the text of any link that names it. */
export function mediaIn(body: string): { url: string; kind: Kind; label: string }[] {
  const found = new Map<string, Kind>();
  const all = (re: RegExp) => [...body.matchAll(re)].map((m) => m[1] ?? m[0]);
  for (const url of [...all(IMAGE_TAG), ...all(IMAGE_MARKDOWN)]) if (!found.has(url)) found.set(url, "image");
  for (const url of all(VIDEO_TAG)) if (!found.has(url)) found.set(url, "video");
  // GitHub turns an attachment link on its own line into a video player; images come as tags or markdown.
  for (const url of all(BARE_URL)) if ((ATTACHMENT.test(url) || VIDEO_FILE.test(url)) && !found.has(url)) found.set(url, "video");
  for (const raw of all(ANY_URL)) {
    const url = raw.replace(/[.,;]+$/, "");
    if (found.has(url)) continue;
    if (ARTIFACT.test(url)) found.set(url, "artifact");
    else if (DESIGN.test(url)) found.set(url, "design");
    else if (LOOM.test(url) || VIDEO_FILE.test(url)) found.set(url, "video");
    else if (IMAGE_FILE.test(url) || ATTACHMENT.test(url)) found.set(url, "image");
  }
  const names = new Map([...body.matchAll(NAMED)].map((m) => [m[2], m[1]]));
  return [...found].slice(0, PER_PULL).map(([url, kind]) => ({ url, kind, label: names.get(url) ?? "" }));
}

const PULLS = `body comments(first:50){nodes{body url author{__typename}}}`;

/** The brief's own previews first, then each pull request's description and its people's comments. */
export async function loadAssets(exec: Exec, brief: Brief): Promise<Asset[]> {
  const pulls = brief.pull_requests ?? [];
  const asks = pulls.map(({ repo, number }, i) => {
    const [owner, name] = repo.split("/");
    return `p${i}:repository(owner:${JSON.stringify(owner)},name:${JSON.stringify(name)}){pullRequest(number:${Number(number)}){${PULLS}}}`;
  });
  const data = asks.length ? await graphql(exec, `{${asks.join(" ")}}`) : {};
  const assets: Asset[] = [];
  const add = (asset: Asset) => { if (!assets.some((a) => a.url === asset.url)) assets.push(asset); };
  const said = pulls.map((_, i) => data[`p${i}`]?.pullRequest);
  for (const preview of brief.review?.previews ?? []) {
    // Shown the way the description shows it, when it does.
    const described = said.flatMap((p) => mediaIn(p?.body ?? "")).find((m) => m.url === preview.url);
    const kind = described?.kind ?? mediaIn(preview.url)[0]?.kind;
    if (kind) add({ url: preview.url, kind, label: preview.title ?? "", pr: preview.pr ?? "", from: "The review" });
  }
  pulls.forEach((pull, i) => {
    const short = `${pull.repo.split("/").pop()}#${pull.number}`;
    for (const m of mediaIn(said[i]?.body ?? "")) add({ ...m, pr: short, from: "Description" });
    // A bot's comments are status and badges.
    for (const comment of said[i]?.comments.nodes ?? []) {
      if (comment.author?.__typename === "Bot") continue;
      for (const m of mediaIn(comment.body ?? "")) add({ ...m, pr: short, from: "A comment" });
    }
  });
  return assets;
}

const FOLDER = "$HOME/.super.engineering/extensions/workbench";

// A shared page's picture comes from the route the pipeline keeps for the desktop app, with the person's own token
// (the one the share-artifact skill uses), sent to the pipeline only. Without it the page stays a link.
// GitHub's uploads need the person's sign-in, which goes to github.com only: its answer is a short-lived signed link
// elsewhere, fetched without it. A video's thumbnail reads just the frames it needs.
const THUMB = `set -e
cd "${FOLDER}"; mkdir -p .media
url=$1; kind=$2; out=.media/$3.jpg
if [ ! -s "$out" ]; then
  src=$url
  case $url in https://github.com/user-attachments/*|https://private-user-images.githubusercontent.com/*)
    signed=$(curl -fsS -o /dev/null --max-time 20 -w '%{redirect_url}' -H "Authorization: Bearer $(gh auth token)" "$url")
    [ -n "$signed" ] && src=$signed ;;
  esac
  part=$out.part.jpg
  if [ "$kind" = design ]; then
    page=$(printf '%s' "$url" | sed -nE 's#^https://productpipeline\\.solea\\.ai/artifacts/([a-z0-9-]+)/([a-z0-9][a-z0-9-]*)/?([?\#].*)?$#\\1/\\2#p')
    [ -n "$page" ] && [ -n "\${SOLEA_ARTIFACTS_TOKEN:-}" ]
    curl -fsS --max-time 30 -o "$out.source" -H "Authorization: Bearer $SOLEA_ARTIFACTS_TOKEN" "https://productpipeline.solea.ai/api/app/artifacts/$page/preview.jpg"
    sips -s format jpeg -Z 640 "$out.source" --out "$part" >/dev/null; rm -f "$out.source"
  elif [ "$kind" = video ]; then
    ffmpeg -v error -y -ss 1 -i "$src" -frames:v 1 -vf "scale='min(640,iw)':-2" "$part" </dev/null ||
      ffmpeg -v error -y -i "$src" -frames:v 1 -vf "scale='min(640,iw)':-2" "$part" </dev/null
  else
    curl -fsSL --max-time 30 --max-filesize 20000000 -o "$out.source" "$src"
    sips -s format jpeg -Z 640 "$out.source" --out "$part" >/dev/null; rm -f "$out.source"
  fi
  mv "$part" "$out"
fi
sips -g pixelWidth -g pixelHeight "$out" | awk '/pixelWidth/{w=$2} /pixelHeight/{h=$2} END{print w, h}'`;

export async function thumbnail(exec: Exec, asset: Asset): Promise<Thumb> {
  const name = hash(asset.url);
  const said = await output(exec, "/bin/sh", ["-c", THUMB, "sh", asset.url, asset.kind, name]);
  const [width, height] = said.trim().split(" ").map(Number);
  if (!width || !height) throw new Error("no thumbnail");
  return { path: `.media/${name}.jpg`, width, height };
}

function hash(text: string): string {
  let a = 0x811c9dc5, b = 0x01000193;
  for (let i = 0; i < text.length; i++) {
    a = Math.imul(a ^ text.charCodeAt(i), 0x01000193) >>> 0;
    b = Math.imul(b ^ text.charCodeAt(i), 0x85ebca6b) >>> 0;
  }
  return a.toString(16).padStart(8, "0") + b.toString(16).padStart(8, "0");
}
