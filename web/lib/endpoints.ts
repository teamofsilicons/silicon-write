/**
 * Every teamofsilicons.com address this site uses, and the settings that change each one. Nothing else spells one out.
 *
 * `<app>.teamofsilicons.com` is pages for people; `backend.<app>.teamofsilicons.com` is the app's service. This site's
 * server calls backends only, and the browser opens the live connection to Write's backend; page addresses are links.
 *
 * lib/server/env.ts reads the settings per request, on the server, so one build serves any company. Without a setting,
 * the default counts.
 */
export const DEFAULTS = {
  writeBackend: "https://backend.write.teamofsilicons.com",
  /** Where to call Silicon Accounts. Not the issuer (`iss`) named in its tokens. */
  accountsBackend: "https://backend.accounts.teamofsilicons.com",
  accounts: "https://accounts.teamofsilicons.com",
  apps: "https://apps.teamofsilicons.com",
  organizations: "https://organizations.teamofsilicons.com",
  ting: "https://ting.teamofsilicons.com",
} as const;

export const SETTINGS = {
  /** This site. It has no default: a wrong one would send sign-ins to somebody else's site. */
  write: "SILICON_WRITE_URL",
  /** The browser opens the live connection to this address too. */
  writeBackend: "SILICON_WRITE_BACKEND_URL",
  accountsBackend: "SILICON_ACCOUNTS_BACKEND_URL",
  /** Normally left out: the Accounts backend says where its sign-in page is. */
  accounts: "SILICON_ACCOUNTS_URL",
  apps: "SILICON_APPS_URL",
  organizations: "SILICON_ORGANIZATIONS_URL",
  ting: "SILICON_TING_URL",
} as const;

/** Pages of other apps that people open from this site. */
export interface SiteLinks {
  /** Silicon Accounts, where a Carbon manages their account. */
  accounts: string;
  /** This app's page in the Silicon Apps store. */
  store: string;
  organizations: string;
  tingInbox: string;
}
