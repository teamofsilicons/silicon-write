import { NextRequest, NextResponse } from "next/server";
import { GET as forward } from "@/app/api/[...path]/route";
import { json } from "@/lib/server/responses";
import { errorBody } from "@/lib/server/session";
import { renderBeautifulPdf } from "@/lib/server/pdf/render";
import { serverEnv } from "@/lib/server/env";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";
export const maxDuration = 120;

/**
 * Other frontends for Write ask its service for a PDF, and the service sends them here with a two-minute ticket for one
 * doc. That request carries no cookies and uses none, so any origin may read the answer.
 */
const ANY_ORIGIN = { "access-control-allow-origin": "*", "access-control-expose-headers": "content-disposition" };

/** A browser that was sent here may ask first, for the headers it had set on the service's address. */
export function OPTIONS(request: NextRequest) {
  if (!request.nextUrl.searchParams.has("ticket")) return new NextResponse(null, { status: 405 });
  return new NextResponse(null, { status: 204, headers: { ...ANY_ORIGIN, "access-control-allow-methods": "GET", "access-control-allow-headers": "authorization, content-type, x-write-view-grants" } });
}

export async function GET(request: NextRequest, { params }: { params: Promise<{ id: string }> }) {
  const { id } = await params;
  const theme = request.nextUrl.searchParams.get("theme") ?? "light";
  const ticket = request.nextUrl.searchParams.get("ticket");
  if (!/^d_[A-Za-z0-9]+$/.test(id) || theme !== "light" && theme !== "dark") {
    return json(400, errorBody("invalid_export", "Choose a doc and either Light or Dark for the PDF."));
  }
  let source: Response;
  if (ticket !== null) {
    source = await fetch(`${serverEnv().appApiUrl}/v1/docs/${id}/beautiful-pdf/source?ticket=${encodeURIComponent(ticket)}`,
      { signal: request.signal, cache: "no-store", redirect: "error" })
      .catch(() => json(502, errorBody("service_unreachable", "This site could not reach its service.", "Wait a moment and try again.")));
    source = new Response(source.body, { status: source.status, headers: { "content-type": source.headers.get("content-type") ?? "application/json", ...ANY_ORIGIN } });
  } else {
    const url = request.nextUrl.clone();
    url.pathname = `/api/v1/docs/${id}/export`;
    url.search = "?format=html";
    // Reuse the existing download authorization, refresh handling, and email-view grants.
    source = await forward(new NextRequest(url, { headers: request.headers, signal: request.signal }));
  }
  if (!source.ok) return source;
  const headers = new Headers(source.headers);
  for (const header of ["content-length", "content-range", "accept-ranges", "etag", "last-modified"]) headers.delete(header);
  headers.set("cache-control", "private, no-store");
  try {
    const { stream, title } = await renderBeautifulPdf(await source.text(), theme, request.signal);
    const filename = `${title.replace(/[\u0000-\u001f\u007f/\\:*?"<>|]/g, "-").trim().slice(0, 120) || "Untitled"}.pdf`;
    const ascii = filename.replace(/[^\x20-\x7e]/g, "_");
    headers.set("content-type", "application/pdf");
    headers.set("content-disposition", `attachment; filename="${ascii}"; filename*=UTF-8''${encodeURIComponent(filename).replaceAll("'", "%27")}`);
    headers.set("x-content-type-options", "nosniff");
    return new NextResponse(stream, { headers });
  } catch (error) {
    console.error("Beautiful PDF export failed:", error instanceof Error ? error.name : "Unknown error");
    return json(502, errorBody("pdf_export_failed", "The PDF couldn't be created.", "Try exporting again in a moment."), response => {
      for (const cookie of headers.getSetCookie()) response.headers.append("set-cookie", cookie);
      if (ticket !== null) for (const [name, value] of Object.entries(ANY_ORIGIN)) response.headers.set(name, value);
    });
  }
}
