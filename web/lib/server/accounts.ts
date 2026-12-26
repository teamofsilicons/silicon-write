/**
 * Where Silicon Accounts' pages are. Whoever runs their own Accounts sets only its backend address: the backend names
 * its sign-in page itself, in /.well-known/openid-configuration. SILICON_ACCOUNTS_URL overrides that.
 */
import { DEFAULTS } from "../endpoints";
import { isHttpsOrLoopback, serverEnv, type ServerEnv } from "./env";

const KEEP_MS = 10 * 60_000;
let known: { backend: string; at: number; signIn: string } | null = null;
let failed: { backend: string; at: number } | null = null;

/** The hosted sign-in page, or null when the Accounts backend can't be asked for it. */
export async function signInPage(env: ServerEnv = serverEnv()): Promise<string | null> {
  if (env.accountsUrl) return `${env.accountsUrl}/authorize`;
  const backend = env.accountsApiUrl;
  if (known?.backend === backend && Date.now() - known.at < KEEP_MS) return known.signIn;
  try {
    const response = await fetch(`${backend}/.well-known/openid-configuration`, { cache: "no-store", redirect: "error", signal: AbortSignal.timeout(5_000) });
    const found: unknown = response.ok ? ((await response.json()) as { authorization_endpoint?: unknown }).authorization_endpoint : null;
    if (typeof found === "string" && isHttpsOrLoopback(found)) {
      known = { backend, at: Date.now(), signIn: found };
      return found;
    }
    console.error(`Silicon Accounts at ${backend} answered HTTP ${response.status} without a usable authorization_endpoint.`);
  } catch (error) {
    console.error(`Silicon Accounts at ${backend} could not be asked for its sign-in page:`, error instanceof Error ? error.message : String(error));
  }
  failed = { backend, at: Date.now() };
  // An address that worked before is better than none.
  if (known?.backend === backend) return known.signIn;
  return backend === DEFAULTS.accountsBackend ? `${DEFAULTS.accounts}/authorize` : null;
}

/** Silicon Accounts' pages, where a Carbon manages their account. */
export async function accountsOrigin(): Promise<string> {
  try {
    const env = serverEnv();
    if (env.accountsUrl) return env.accountsUrl;
    const backend = env.accountsApiUrl;
    if (backend === DEFAULTS.accountsBackend) return DEFAULTS.accounts;
    // Only a link: pages don't wait for an Accounts that just failed to answer.
    const down = failed?.backend === backend && Date.now() - failed.at < 30_000;
    return new URL((down ? null : await signInPage(env)) ?? backend).origin;
  } catch {
    return DEFAULTS.accounts;
  }
}
