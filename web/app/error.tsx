"use client";

/**
 * A page crashed while rendering: say so plainly, keep the digest for a report, and offer to try again. This boundary is
 * part of every page's script, the public pages included, so both actions use Silicon UI's ButtonLink: it has Button's
 * look without Button's motion library.
 */
import { useEffect, type AnchorHTMLAttributes, type ButtonHTMLAttributes } from "react";
import { RotateCcw } from "lucide-react";
import { ButtonLink } from "@teamofsilicons/silicon-ui/button-link";
import { Problem } from "@/components/foundation/feedback/problem";

/** What ButtonLink draws for "Try again": a real <button>, because it acts on this page instead of leading to another. */
function PlainButton(props: AnchorHTMLAttributes<HTMLAnchorElement> & { href: string }) {
  const own = { ...props, href: undefined };
  return <button {...(own as ButtonHTMLAttributes<HTMLButtonElement>)} type="button" />;
}

export default function ErrorPage({ error, reset }: { error: Error & { digest?: string }; reset: () => void }) {
  useEffect(() => {
    console.error(error);
  }, [error]);
  return (
    <main id="main">
      <Problem
        icon={<RotateCcw strokeWidth={1.5} />}
        title="This page stopped working"
        reference={error.digest}
        actions={
          <>
            <ButtonLink as={PlainButton} href="" variant="secondary" data-sq="surface" onClick={reset}>Try again</ButtonLink>
            <ButtonLink href="/" variant="ghost" data-sq="surface">Go to the home page</ButtonLink>
          </>
        }
      >
        <p>Something in the page failed{error.digest ? "" : `: ${error.message || "an unexpected error"}`}. Try again; if it keeps happening, quote the reference below when you report it.</p>
      </Problem>
    </main>
  );
}
