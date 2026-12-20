// Optional Cloudflare Worker for silent opt-in GitHub Issue reporting
// Deploy with: wrangler deploy
// Bindings required:
//   - env.GH_TOKEN (fine-grained PAT with Issues:write on Incogneat01234/civ6-p2p-sync ONLY)
//   - env.REPO = "Incogneat01234/civ6-p2p-sync"
//   - env.KV (KV namespace for 24h fingerprint deduplication)
//   - env.RL (Rate Limiting binding)

export default {
  async fetch(req, env) {
    if (req.method !== "POST") return new Response("POST only", { status: 405 });
    const ip = req.headers.get("CF-Connecting-IP") || "unknown";
    if (env.RL) {
      const { success } = await env.RL.limit({ key: ip });
      if (!success) return new Response("rate limited", { status: 429 });
    }

    const raw = await req.text();
    if (raw.length > 60000) return new Response("too large", { status: 413 });
    let r;
    try {
      r = JSON.parse(raw);
    } catch {
      return new Response("invalid json", { status: 400 });
    }
    if (!/^\d+\.\d+\.\d+$/.test(r.launcherVersion || "")) {
      return new Response("invalid version", { status: 400 });
    }

    const scrub = (s) =>
      String(s ?? "")
        .replace(/[A-Z]:\\Users\\[^\\\s]+/gi, "%USERPROFILE%")
        .replace(/7656119\d{10}/g, "STEAM_ID")
        .replace(/\b(?!127\.0\.0\.)\d{1,3}(\.\d{1,3}){3}\b/g, "REDACTED_IP")
        .replace(/[\w.+-]+@[\w-]+\.[\w.]+/g, "REDACTED_EMAIL")
        .slice(0, 50000);

    const fpBytes = new Uint8Array(
      await crypto.subtle.digest(
        "SHA-256",
        new TextEncoder().encode(`${r.kind}|${r.modHash}|${r.desyncTurn}`)
      )
    );
    const fp = [...fpBytes.slice(0, 6)]
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");

    if (env.KV) {
      if (await env.KV.get(fp)) return new Response("duplicate", { status: 200 });
      await env.KV.put(fp, "1", { expirationTtl: 86400 });
    }

    const gh = await fetch(`https://api.github.com/repos/${env.REPO}/issues`, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${env.GH_TOKEN}`,
        "User-Agent": "civ6-p2p-reporter",
        Accept: "application/vnd.github+json",
      },
      body: JSON.stringify({
        title: `[${scrub(r.kind)}] v${scrub(r.launcherVersion)} (${fp})`,
        body: "```json\n" + scrub(JSON.stringify(r, null, 2)) + "\n```",
        labels: ["auto-report", r.kind === "oos" ? "oos" : "mod-compat"],
      }),
    });

    return new Response(gh.ok ? "ok" : "upstream error", {
      status: gh.ok ? 201 : 502,
    });
  },
};
