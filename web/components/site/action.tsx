/**
 * Silicon UI's ButtonLink for the public pages: a plain <a> (server-rendered, no client router) with this app's squircle.
 *
 *   <Action href="/docs">Read the docs</Action>
 *   <Action href="/docs/apps/start/publish" variant="secondary">Publish an app</Action>
 */
import { ButtonLink, type ButtonLinkProps } from "@teamofsilicons/silicon-ui/button-link";

export type ActionProps = Omit<ButtonLinkProps, "as">;

export function Action(props: ActionProps) {
  return <ButtonLink {...props} data-sq="surface" />;
}
