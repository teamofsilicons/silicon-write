"use client";

/** The other apps' pages this site links to, read from the server's settings and shared with client components. */
import { createContext, useContext } from "react";
import type { SiteLinks } from "@/lib/endpoints";

const Context = createContext<SiteLinks | null>(null);
export const SiteLinksProvider = Context.Provider;

export function useSiteLinks(): SiteLinks {
  const links = useContext(Context);
  if (!links) throw new Error("useSiteLinks needs <Providers links>");
  return links;
}
