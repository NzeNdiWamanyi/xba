import { beforeEach, expect, test, vi } from "vitest";
import { createSession, csrfHeader, fetchMe, logout } from "./auth";

beforeEach(() => { vi.restoreAllMocks(); });

test("createSession posts the device token", async () => {
  const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("{}"));
  await createSession("device-secret");
  expect(fetchMock).toHaveBeenCalledWith("/auth/session", expect.objectContaining({ method: "POST", body: JSON.stringify({ device_token: "device-secret" }) }));
});

test("fetchMe returns null for an expired session", async () => {
  vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("{}", { status: 401 }));
  await expect(fetchMe()).resolves.toBeNull();
});

test("csrfHeader reads the double-submit cookie", () => {
  Object.defineProperty(document, "cookie", { configurable: true, value: "other=1; xba_csrf=token-value" });
  expect(csrfHeader()).toEqual({ "x-csrf-token": "token-value" });
});

test("logout sends the csrf header", async () => {
  Object.defineProperty(document, "cookie", { configurable: true, value: "xba_csrf=token-value" });
  const fetchMock = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response(null, { status: 204 }));
  await logout();
  expect(fetchMock).toHaveBeenCalledWith("/auth/session", expect.objectContaining({ method: "DELETE", headers: { "x-csrf-token": "token-value" } }));
});
