// The email queue (implementation plan P7.5): each message, as control sent it (MailSchema),
// rendered with the server's templates (server/src/services/email.py) and delivered through
// Resend's API. Every value that goes into the HTML is escaped (the server escaped only the
// notices'); the subjects and plain-text bodies are the server's word for word.
//
// Delivery is at least once. A message that doesn't parse, or that Resend refuses for good
// (a 4xx other than 429), is acknowledged and dropped (logged by kind, never by address).
// A 429, a 5xx or an unreachable Resend is retried with a backoff, and after max_retries the
// message goes to the dead-letter queue (an alert). Without RESEND_API_KEY (a development
// stack) nothing is sent: each message is logged by kind and acknowledged.

import { type Mail, MailSchema } from "@swarm/contracts";

// The TiDani brand's light palette (brand/tokens.json): plum on a pale ground. Light,
// because mail apps that force a theme handle a light message best.
const BG = "#faf6fa";
const SURFACE = "#ffffff";
const SURF2 = "#f1e6f0";
const BORDER = "#e6d6e6";
const BORDER2 = "#e6d6e6";
const TEXT = "#25122a";
const TEXT2 = "#25122a";
const TEXT3 = "#654f69";
const TEXT4 = "#654f69";
const ACCENT = "#5b1f55";
const ON_ACCENT = "#ffffff";
const FONT = "-apple-system,BlinkMacSystemFont,'Segoe UI',Helvetica,Arial,sans-serif";
const MONO = "'Courier New',Courier,monospace";

/** Python's html.escape: &, <, >, " and '. */
export function escape(text: string): string {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#x27;");
}

function wrap(title: string, body: string): string {
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width,initial-scale=1.0">
  <meta name="color-scheme" content="light">
  <meta name="supported-color-schemes" content="light">
  <title>${escape(title)}</title>
  <style>
    @media only screen and (max-width:600px) {
      .card { padding:28px 20px !important; }
      .h1   { font-size:20px !important; }
    }
  </style>
</head>
<body style="margin:0;padding:0;background-color:${BG};">
<table width="100%" cellpadding="0" cellspacing="0" border="0" style="background-color:${BG};">
  <tr>
    <td align="center" valign="top" style="padding:48px 16px 40px;">
      <table width="520" cellpadding="0" cellspacing="0" border="0" style="max-width:520px;width:100%;">
        <tr>
          <td align="center" style="padding-bottom:32px;">
            <table cellpadding="0" cellspacing="0" border="0">
              <tr>
                <td style="padding:4px 0;">
                  <span style="font-family:${FONT};font-size:22px;font-weight:700;letter-spacing:-0.01em;color:${ACCENT};">TiDani</span>
                </td>
              </tr>
            </table>
          </td>
        </tr>
        <tr>
          <td class="card" style="background-color:${SURFACE};border:1px solid ${BORDER};border-radius:18px;padding:40px 36px;">
            ${body}
          </td>
        </tr>
        <tr>
          <td align="center" style="padding:24px 0 0;">
            <p style="margin:0;font-size:12px;color:${TEXT4};font-family:${FONT};">
              &copy; 2026 TiDani &nbsp;&middot;&nbsp; Answers from your company's own files
            </p>
          </td>
        </tr>
      </table>
    </td>
  </tr>
</table>
</body>
</html>`;
}

const heading = (h: string, sub: string, pad = 32) => `
  <tr>
    <td align="center" style="padding-bottom:6px;">
      <h1 class="h1" style="margin:0;font-size:22px;font-weight:700;color:${TEXT};letter-spacing:-0.01em;line-height:1.3;font-family:${FONT};">${h}</h1>
    </td>
  </tr>
  <tr>
    <td align="center" style="padding-bottom:${String(pad)}px;">
      <p style="margin:0;font-size:15px;color:${TEXT3};font-family:${FONT};">${sub}</p>
    </td>
  </tr>`;

const card = (label: string, value: string, extra = "") => `
  <tr>
    <td align="center" style="padding-bottom:28px;">
      <table cellpadding="0" cellspacing="0" border="0" style="max-width:360px;width:100%;">
        <tr>
          <td style="background-color:${SURF2};border:1px solid ${BORDER2};border-radius:12px;padding:16px 24px;text-align:center;">
            <p style="margin:0 0 6px;font-size:10px;font-weight:700;letter-spacing:0.12em;text-transform:uppercase;color:${TEXT3};font-family:${FONT};">${label}</p>
            <p style="margin:0;font-size:20px;font-weight:700;color:${TEXT};font-family:${FONT};">${value}</p>${extra}
          </td>
        </tr>
      </table>
    </td>
  </tr>`;

const copy = (text: string, pad = 32) => `
  <tr>
    <td align="center" style="padding-bottom:${String(pad)}px;">
      <p style="margin:0;font-size:14px;line-height:1.75;color:${TEXT2};text-align:center;font-family:${FONT};">${text}</p>
    </td>
  </tr>`;

const fine = (text: string) => `
  <tr>
    <td style="border-top:1px solid ${BORDER};padding-top:20px;">
      <p style="margin:0;font-size:12px;color:${TEXT4};text-align:center;font-family:${FONT};">${text}</p>
    </td>
  </tr>`;

const table = (rows: string) => `<table width="100%" cellpadding="0" cellspacing="0" border="0">${rows}
</table>`;

function notice(h: string, sub: string, workspace: string, message: string): string {
  return wrap(h, table(heading(escape(h), escape(sub), 28) + card("WORKSPACE", escape(workspace)) + `
  <tr>
    <td align="center">
      <p style="margin:0;font-size:14px;line-height:1.6;color:${TEXT2};font-family:${FONT};">${escape(message)}</p>
    </td>
  </tr>`));
}

export interface Rendered {
  readonly subject: string;
  readonly text: string;
  readonly html: string;
}

/** The server's subject, plain text and HTML for `mail`. */
export function render(mail: Mail): Rendered {
  switch (mail.kind) {
    case "otp": {
      const spaced = `${mail.otp.slice(0, 3)}&nbsp;&nbsp;${mail.otp.slice(3)}`;
      return {
        subject: "Your TiDani verification code",
        text: `Your TiDani verification code is: ${mail.otp}\n\nThis code expires in 10 minutes.\nDo not share this code with anyone.`,
        html: wrap("Your TiDani verification code", table(heading("Verification code", "Enter this code to verify your identity") + `
  <tr>
    <td align="center" style="padding-bottom:24px;">
      <table cellpadding="0" cellspacing="0" border="0">
        <tr>
          <td style="background-color:${SURF2};border:1px solid ${BORDER2};border-radius:14px;padding:22px 44px;text-align:center;">
            <span style="font-family:${MONO};font-size:38px;font-weight:800;letter-spacing:0.1em;color:${ACCENT};">${spaced}</span>
          </td>
        </tr>
      </table>
    </td>
  </tr>
  <tr>
    <td align="center" style="padding-bottom:32px;">
      <p style="margin:0;font-size:13px;color:${TEXT3};font-family:${FONT};">Expires in&nbsp;<strong style="color:${TEXT2};">10 minutes</strong></p>
    </td>
  </tr>` + fine("Never share this code with anyone. TiDani will never ask for it."))),
      };
    }
    case "invite":
      return {
        subject: "You've been added to a TiDani workspace",
        text: `You've been invited to join ${mail.workspace} on TiDani.\n\nSet your password to accept the invite: ${mail.joinUrl}\n\nThen sign in to TiDani with this email address, on the web or in the desktop app.`,
        html: wrap("You've been invited to TiDani", table(heading("You've been invited", "to join a workspace on TiDani") + card("WORKSPACE", escape(mail.workspace)) + `
  <tr>
    <td align="center" style="padding-bottom:24px;">
      <table cellpadding="0" cellspacing="0" border="0">
        <tr>
          <td style="border-radius:10px;background-color:${ACCENT};">
            <a href="${escape(mail.joinUrl)}" style="display:inline-block;padding:13px 28px;font-size:14px;font-weight:700;color:${ON_ACCENT};text-decoration:none;font-family:${FONT};border-radius:10px;">Accept invite &amp; set your password</a>
          </td>
        </tr>
      </table>
    </td>
  </tr>` + copy("Click the button above to set a password, then sign in to TiDani with this email address, on the web or in the desktop app.")
          + fine("This link expires in 30 days. If you weren&rsquo;t expecting this invitation you can safely ignore this email."))),
      };
    case "team_invite": {
      const role = `
            <p style="margin:8px 0 0;font-size:11px;font-weight:600;letter-spacing:0.08em;text-transform:uppercase;color:${ACCENT};font-family:${FONT};">Role: ${escape(mail.role)}</p>`;
      const description = mail.description === "" ? "" : `
  <tr>
    <td align="center" style="padding-bottom:24px;">
      <p style="margin:0;font-size:13px;line-height:1.6;color:${TEXT3};text-align:center;font-family:${FONT};">${escape(mail.description)}</p>
    </td>
  </tr>`;
      return {
        subject: `You've been added to ${mail.team} on TiDani`,
        text: `You have been added to the team '${mail.team}' on the '${mail.workspace}' TiDani workspace as a ${mail.role}.\n\nSign in to TiDani with this email address to use your team's resources.`,
        html: wrap(`You've been added to ${mail.team} on TiDani`, table(
          heading("You've been added to a team", `on the <strong style="color:${TEXT2};">${escape(mail.workspace)}</strong> workspace`, 28)
          + card("TEAM", escape(mail.team), role) + description
          + copy("Sign in to TiDani with this email address to use the resources shared with your team.")
          + fine("If you weren&rsquo;t expecting this, you can safely ignore this email."),
        )),
      };
    }
    case "member_removed":
      return {
        subject: `You have been removed from the ${mail.workspace} TiDani workspace`,
        text: `You have been removed from the workspace '${mail.workspace}' by one of its administrators. Your access has ended.`,
        html: notice("You've been removed", "from a TiDani workspace", mail.workspace, "One of the workspace's administrators removed you. Your access has ended."),
      };
    case "workspace_deletion_warning":
      return {
        subject: `Your ${mail.workspace} TiDani workspace will be permanently deleted in ${String(mail.daysLeft)} days`,
        text: `The workspace '${mail.workspace}' will be permanently deleted on ${mail.purgeDate} (in ${String(mail.daysLeft)} days), together with every member's account and the workspace's data, chat history included. This cannot be undone.\n\nOne thing is kept: a security log of account and admin actions, which holds no questions or answers, is kept for 7 years. Backups of the deleted data expire within about 30 days after.\n\nTo keep it, sign in to TiDani before then: signing in as the owner restores the workspace and everyone in it.`,
        html: notice("Permanent deletion approaching", `in ${String(mail.daysLeft)} days`, mail.workspace,
          `On ${mail.purgeDate} this workspace will be permanently deleted with every member's account and its data, chat history included. Only a security log of account and admin actions is kept, for 7 years; it holds no questions or answers. Backups expire within about 30 days after. To keep the workspace, sign in as the owner before then.`),
      };
    case "account_deletion_warning":
      return {
        subject: `Your TiDani account will be permanently deleted in ${String(mail.daysLeft)} days`,
        text: `Your TiDani account will be permanently deleted on ${mail.purgeDate} (in ${String(mail.daysLeft)} days), together with your chat history and everything else stored for it. This cannot be undone.\n\nIf you belong to a workspace, two kinds of records stay with it: its security log of account and admin actions, kept for 7 years, and its usage records (when questions were asked and how they went), kept for up to 400 days. Neither holds your questions or answers. Backups of the deleted data expire within about 30 days after.\n\nTo keep your account, sign in before then.`,
        html: notice("Permanent deletion approaching", `in ${String(mail.daysLeft)} days`, "Your TiDani account",
          `On ${mail.purgeDate} your account will be permanently deleted with your chat history and everything else stored for it. If you belong to a workspace, it keeps its security log (7 years) and usage records (up to 400 days), neither of which holds your questions or answers. Backups expire within about 30 days after. To keep your account, sign in before then.`),
      };
    case "member_deletion_warning":
      return {
        subject: `${mail.member}'s account will be permanently deleted in ${String(mail.daysLeft)} days`,
        text: `The account of ${mail.member} in '${mail.workspace}', which you deleted, will be permanently deleted on ${mail.purgeDate} (in ${String(mail.daysLeft)} days), with its chat history and the rest of its data. The workspace keeps its security log of account and admin actions for 7 years and its usage records for up to 400 days; neither holds questions or answers.\n\nIf this was a mistake, cancel the deletion from the workspace's users page before then.`,
        html: notice("Account will be permanently deleted", `in ${String(mail.daysLeft)} days`, mail.workspace,
          `You deleted the account of ${mail.member}. On ${mail.purgeDate} it will be permanently deleted with its chat history and the rest of its data; the workspace's security log (7 years) and usage records (up to 400 days) are kept, and hold no questions or answers. To undo it, cancel the deletion from the workspace's users page before then.`),
      };
    case "workspace_deleted":
      return {
        subject: `The ${mail.workspace} TiDani workspace was deleted`,
        text: `The workspace '${mail.workspace}' was deleted by ${mail.by}.\n\nAccess is suspended now. The data is kept for ${String(mail.days)} days and then permanently deleted, except a security log of account and admin actions, which holds no questions or answers and is kept for 7 years. If the workspace owner or an admin signs in again within that time, the workspace and everyone in it is restored.`,
        html: notice("Workspace deleted", `deleted by ${mail.by}`, mail.workspace,
          `Access is suspended now. The data is kept for ${String(mail.days)} days, then permanently deleted, except a security log of account and admin actions (no questions or answers), kept for 7 years. If the owner or an admin signs in again within that time, the workspace and everyone in it is restored.`),
      };
    case "workspace_restored":
      return {
        subject: `The ${mail.workspace} TiDani workspace was restored`,
        text: `The workspace '${mail.workspace}' has been restored. You can sign in and use it again.`,
        html: notice("Workspace restored", "welcome back", mail.workspace, "The workspace has been restored. You can sign in and use it again."),
      };
  }
}

function log(event: string, fields: Record<string, string | number> = {}): void {
  console.log(JSON.stringify({ event, ...fields }));
}

/** Seconds to wait before attempt n+1: 30 s, doubling, at most an hour. */
const backoff = (attempts: number): number => Math.min(3_600, 30 * 2 ** Math.max(0, attempts - 1));

export async function email(batch: MessageBatch, env: Env): Promise<void> {
  const key = env.RESEND_API_KEY ?? "";
  for (const message of batch.messages) {
    const parsed = MailSchema.safeParse(message.body);
    if (!parsed.success) {
      log("email_dropped_malformed");
      message.ack();
      continue;
    }
    const mail = parsed.data;
    if (key === "") {
      log("email_not_configured", { kind: mail.kind });
      message.ack();
      continue;
    }
    const { subject, text, html } = render(mail);
    let status: number;
    try {
      const response = await fetch(`${env.RESEND_API_URL.replace(/\/+$/, "")}/emails`, {
        method: "POST",
        headers: { Authorization: `Bearer ${key}`, "Content-Type": "application/json", "Idempotency-Key": message.id },
        body: JSON.stringify({ from: env.EMAIL_FROM, to: [mail.to], subject, text, html }),
      });
      status = response.status;
    } catch (err) {
      log("email_unreachable", { kind: mail.kind, error_type: err instanceof Error ? err.name : typeof err });
      message.retry({ delaySeconds: backoff(message.attempts) });
      continue;
    }
    if (status >= 200 && status < 300) {
      log("email_sent", { kind: mail.kind });
      message.ack();
    } else if (status === 429 || status >= 500) {
      log("email_retry", { kind: mail.kind, status });
      message.retry({ delaySeconds: backoff(message.attempts) });
    } else {
      // Refused for good (a bad address, an unverified sender): retrying won't change it.
      log("email_refused", { kind: mail.kind, status });
      message.ack();
    }
  }
}
