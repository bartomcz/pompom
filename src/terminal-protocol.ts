export interface ResumeReport {
  sessionId: string | null;
  project: string | null;
}

function decode(text: string): string {
  return new TextDecoder("utf-8", { fatal: true }).decode(
    Uint8Array.from(atob(text), (char) => char.charCodeAt(0)),
  );
}

// Pi's native OSC 7577 reports are metadata only. Never execute reported argv.
export async function piResumeReport(
  payload: string,
  token: string,
): Promise<ResumeReport | null> {
  if (payload.length > 4096 || !token) return null;
  const split = payload.lastIndexOf(":mac=");
  if (split < 0) return null;
  const body = payload.slice(0, split);
  const mac = payload.slice(split + 5);
  if (!/^[a-f0-9]{64}$/.test(mac)) return null;
  const digest = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(`${body}:${token}`),
  );
  const expected = [...new Uint8Array(digest)]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
  if (mac !== expected) return null;
  const fields = new Map(
    body.split(":").map((pair) => {
      const equals = pair.indexOf("=");
      return [pair.slice(0, equals), pair.slice(equals + 1)];
    }),
  );
  const time = Number(fields.get("time"));
  if (!Number.isFinite(time) || Math.abs(Date.now() / 1000 - time) > 300)
    return null;
  if (fields.get("clear") === "1") return { sessionId: null, project: null };
  try {
    const argv = fields.get("argv")?.split(",").map(decode);
    const project = fields.get("cwd");
    const index = argv?.indexOf("--session") ?? -1;
    if (!argv || index < 0 || !argv[index + 1] || !project) return null;
    return { sessionId: argv[index + 1], project: decode(project) };
  } catch {
    return null;
  }
}
