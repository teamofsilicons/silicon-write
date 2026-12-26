/**
 * This site's public addresses for metadata and the public files (robots.txt, the sitemap, llms.txt, the social image).
 * They never throw: a server without its environment still answers its public files (the boot check and proxy.ts
 * report the missing settings), with this machine's address in place of SILICON_WRITE_URL.
 */
import { appConfig } from "../app.config";
import { DEFAULTS, type SiteLinks } from "../endpoints";
import { accountsOrigin } from "./accounts";
import { serverEnv, type ServerEnv } from "./env";

export function publicOrigin(): string {
  try {
    return serverEnv().publicUrl;
  } catch {
    return `http://localhost:${process.env.PORT || "4220"}`;
  }
}

/** The other apps' pages this site links to (the defaults when the settings can't be read). */
export async function siteLinks(): Promise<SiteLinks> {
  let pages: Pick<ServerEnv, "appsUrl" | "organizationsUrl" | "tingUrl">;
  try {
    pages = serverEnv();
  } catch {
    pages = { appsUrl: DEFAULTS.apps, organizationsUrl: DEFAULTS.organizations, tingUrl: DEFAULTS.ting };
  }
  return {
    accounts: await accountsOrigin(),
    store: `${pages.appsUrl}/apps/${appConfig.appId}`,
    organizations: `${pages.organizationsUrl}/`,
    tingInbox: `${pages.tingUrl}/#inbox`,
  };
}
