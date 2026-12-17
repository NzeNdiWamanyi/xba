export const LOGIN_PROMPT =
  "Open XBA and start a Telegram sign-in request to get a login link.";
export const EXPIRED_MESSAGE = "This login link expired. Start again from XBA.";
export const HANDLED_MESSAGE = "This login request was already handled.";
export const DENIED_MESSAGE =
  "This Telegram account is not on the XBA access list. Contact the administrator to request access.";
export const APPROVED_MESSAGE =
  "Sign-in approved. Return to XBA to finish signing in.";

export function approvalDecision(isAllowlisted: boolean): {
  status: "approved" | "denied";
  message: string;
} {
  return isAllowlisted
    ? { status: "approved", message: APPROVED_MESSAGE }
    : { status: "denied", message: DENIED_MESSAGE };
}
