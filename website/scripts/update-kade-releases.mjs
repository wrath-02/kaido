// Saves the releases of Kade for the changelog. Run it after merging Kade into Kaido, and not before,
// because the changelog says that Kaido has everything in them.
import { readFile, writeFile } from "node:fs/promises";

async function load(repository) {
  const response = await fetch(`https://api.github.com/repos/${repository}/releases?per_page=100`);
  if (!response.ok) throw new Error(`GitHub answered ${response.status}`);
  return (await response.json()).filter((release) => !release.draft && !release.prerelease);
}

const file = new URL("../src/data/kade-releases.json", import.meta.url);
const saved = new Map(JSON.parse(await readFile(file, "utf8")).map((release) => [release.tag_name, release]));
const [kade, kaido] = await Promise.all([load("kartikbhalla12/kade"), load("wrath-02/kaido")]);
const releases = kade.map(({ tag_name, published_at, html_url, body }) => ({
  tag_name, published_at, html_url, body,
  merged_after: saved.has(tag_name) ? saved.get(tag_name).merged_after : kaido[0].tag_name,
}));
await writeFile(file, JSON.stringify(releases, null, 2) + "\n");
console.log(`Saved ${releases.length} releases of Kade, the newest is ${releases[0].tag_name}`);
