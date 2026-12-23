ALTER TABLE mail.outbox ADD COLUMN next_attempt_at timestamptz NOT NULL DEFAULT now();
GRANT UPDATE (next_attempt_at) ON mail.outbox TO pintt_notifier;
GRANT UPDATE (next_attempt_at, attempts, gave_up, last_error) ON mail.outbox TO pintt_admin;

ALTER TABLE requests.cases ADD COLUMN notify_attempts integer NOT NULL DEFAULT 0;
ALTER TABLE requests.cases ADD COLUMN notify_after timestamptz NOT NULL DEFAULT now();
GRANT UPDATE (notify_attempts, notify_after) ON requests.cases TO pintt_member, pintt_admin;
