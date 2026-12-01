import {
  deleteRequest,
  getRequest,
  isExpired,
  issueDevice,
  serviceClient,
} from "../_shared/auth_db.ts";
import { corsHeaders } from "../_shared/cors.ts";

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { ...corsHeaders, "Content-Type": "application/json" },
  });
}

Deno.serve(async (request) => {
  if (request.method === "OPTIONS") {
    return new Response("ok", { headers: corsHeaders });
  }
  if (request.method !== "POST") {
    return json(405, { detail: "method not allowed" });
  }

  let requestId = "";
  try {
    const body = await request.json();
    requestId = typeof body?.request_id === "string" ? body.request_id : "";
  } catch {
    return json(400, { detail: "invalid JSON body" });
  }
  if (
    !/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(
      requestId,
    )
  ) {
    return json(400, { detail: "request_id is required" });
  }

  try {
    const client = serviceClient();
    const loginRequest = await getRequest(client, requestId);
    if (!loginRequest || isExpired(loginRequest)) {
      if (loginRequest) await deleteRequest(client, requestId);
      return json(410, { status: "expired" });
    }
    if (loginRequest.status === "pending") {
      return json(200, { status: "pending" });
    }
    if (loginRequest.status === "denied") {
      return json(200, { status: "denied" });
    }

    const deviceToken = await issueDevice(
      client,
      requestId,
      loginRequest.telegram_user_id!,
      loginRequest.telegram_username,
    );
    if (!deviceToken) return json(410, { status: "expired" });
    return json(200, {
      status: "approved",
      device_token: deviceToken,
      telegram_username: loginRequest.telegram_username,
    });
  } catch {
    console.error("login-poll failed");
    return json(500, { detail: "login service error" });
  }
});
