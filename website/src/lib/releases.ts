import saved from "../data/releases.json";
import savedKade from "../data/kade-releases.json";

export const REPOSITORY = "https://github.com/wrath-02/kaido";

// Kaido is a fork of it.
export const KADE = "https://github.com/kartikbhalla12/kade";

interface Asset { name: string; size: number; browser_download_url: string }
interface Release {
  tag_name: string; published_at: string; html_url: string; body: string;
  draft?: boolean; prerelease?: boolean; assets: Asset[];
}

async function load(): Promise<Release[]> {
  try {
    const response = await fetch(
      "https://api.github.com/repos/wrath-02/kaido/releases?per_page=100",
      { signal: AbortSignal.timeout(10_000) },
    );
    if (!response.ok) throw new Error(`GitHub answered ${response.status}`);
    const releases = ((await response.json()) as Release[]).filter((r) => !r.draft && !r.prerelease);
    return releases;
  } catch (error) {
    console.warn("Using the saved releases:", error);
  }
  return saved as Release[];
}

export const releases = await load();

interface KadeRelease {
  tag_name: string; published_at: string; html_url: string; body: string;
  /** Kaido's newest release when this was merged, which doesn't have it yet. */
  merged_after: string | null;
}

// Only the ones that were merged into Kaido, so they are not read from GitHub.
export const kadeReleases = (savedKade as KadeRelease[]).map((release) => ({
  ...release,
  isInKaido: release.merged_after !== releases[0]?.tag_name,
}));

// Empty until the first release.
const latest: Release | undefined = releases[0];
const download = (ending: string) => {
  const asset = latest?.assets.find((asset) => asset.name.endsWith(ending));
  return asset && { url: asset.browser_download_url, size: `${Math.round(asset.size / 1e6)} MB` };
};

export const version = latest?.tag_name.replace(/^v/, "");
export const mac = download(".dmg");
export const windows = download(".exe");
