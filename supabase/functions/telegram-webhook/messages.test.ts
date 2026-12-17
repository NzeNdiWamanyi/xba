import { assertEquals } from "https://deno.land/std@0.224.0/assert/mod.ts";
import { approvalDecision, DENIED_MESSAGE } from "./messages.ts";

Deno.test("non-allowlisted Telegram user receives a denial decision", () => {
  assertEquals(approvalDecision(false), {
    status: "denied",
    message: DENIED_MESSAGE,
  });
});

Deno.test("allowlisted Telegram user receives an approval decision", () => {
  assertEquals(approvalDecision(true).status, "approved");
});
