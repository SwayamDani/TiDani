// Email on the `email` Queue (implementation plan P7.5): what control sends and the consumers
// Worker renders and delivers through Resend. One kind per method of the server's
// EmailService (server/src/services/email.py), with the values each template takes.

import { z } from "zod";

const to = z.string().min(3).max(254);
const short = z.string().max(1_000);

export const MailSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("otp"), to, otp: z.string().regex(/^\d{6}$/) }),
  z.object({ kind: z.literal("invite"), to, workspace: short, joinUrl: z.url().max(2_048) }),
  z.object({ kind: z.literal("team_invite"), to, team: short, workspace: short, role: short, description: short }),
  z.object({ kind: z.literal("member_removed"), to, workspace: short }),
  z.object({ kind: z.literal("workspace_deleted"), to, workspace: short, by: short, days: z.int().min(0) }),
  z.object({ kind: z.literal("workspace_restored"), to, workspace: short }),
  z.object({ kind: z.literal("workspace_deletion_warning"), to, workspace: short, purgeDate: short, daysLeft: z.int().min(0) }),
  z.object({ kind: z.literal("account_deletion_warning"), to, purgeDate: short, daysLeft: z.int().min(0) }),
  z.object({ kind: z.literal("member_deletion_warning"), to, member: short, workspace: short, purgeDate: short, daysLeft: z.int().min(0) }),
]);

export type Mail = z.infer<typeof MailSchema>;
