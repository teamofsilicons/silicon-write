/** GET /reference/api.yaml: the service's own OpenAPI description, at the address this deployment is set to. */
import { NextResponse } from "next/server";
import { EnvError, serverEnv } from "@/lib/server/env";
import { misconfigured } from "@/lib/server/responses";

export const dynamic = "force-dynamic";

export function GET() {
  try {
    return NextResponse.redirect(`${serverEnv().appApiUrl}/openapi.json`, 307);
  } catch (error) {
    if (error instanceof EnvError) return misconfigured(error);
    throw error;
  }
}
