create table if not exists public.allowed_users (
  telegram_user_id bigint primary key,
  telegram_username text not null default '',
  added_at timestamptz not null default now()
);

create table if not exists public.login_requests (
  request_id uuid primary key default gen_random_uuid(),
  ip_hash text not null default '',
  telegram_user_id bigint,
  telegram_username text not null default '',
  status text not null default 'pending'
    check (status in ('pending', 'approved', 'denied')),
  created_at timestamptz not null default now(),
  expires_at timestamptz not null default now() + interval '10 minutes'
);

create table if not exists public.devices (
  device_token_hash text primary key,
  telegram_user_id bigint not null,
  telegram_username text not null default '',
  created_at timestamptz not null default now(),
  last_seen_at timestamptz not null default now(),
  revoked boolean not null default false
);

alter table public.allowed_users enable row level security;
alter table public.login_requests enable row level security;
alter table public.devices enable row level security;
-- No public policies: only service-role callers can access these tables.
revoke all privileges on table public.allowed_users, public.login_requests, public.devices
  from anon, authenticated;
grant all privileges on table public.allowed_users, public.login_requests, public.devices
  to service_role;

create index if not exists login_requests_ip_pending_idx
  on public.login_requests (ip_hash) where status = 'pending';

create index if not exists devices_user_idx
  on public.devices (telegram_user_id);
