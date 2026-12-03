// Sign-in landing page: exchanges the one-time login code for a session
// token (kept in memory only) and manages personal access tokens and, for
// workspace admins, service accounts.
"use strict";

const $ = (id) => document.getElementById(id);
let session = null;

const ERRORS = {
  access_denied: "Sign-in was cancelled.",
  invalid_state: "The sign-in link expired or was already used. Please try again.",
  email_not_verified: "Your Google email address is not verified.",
  domain_not_allowed: "Your Google account is not in an allowed Workspace domain.",
  account_conflict: "This email is already linked to a different Google account.",
  token_exchange_failed: "Google sign-in failed. Please try again.",
  invalid_id_token: "Google returned an invalid identity. Please try again.",
  server_error: "Something went wrong on the server.",
};

async function api(method, path, body) {
  const headers = { "Content-Type": "application/json" };
  if (session) headers.Authorization = `Bearer ${session}`;
  const resp = await fetch(path, { method, headers, body: body ? JSON.stringify(body) : undefined });
  if (!resp.ok) {
    const err = await resp.json().catch(() => ({}));
    throw new Error(err.message || resp.statusText);
  }
  return resp.status === 204 ? null : resp.json();
}

function cell(row, text, className) {
  const td = document.createElement("td");
  td.textContent = text;
  if (className) td.className = className;
  row.appendChild(td);
  return td;
}

const day = (iso) => (iso ? iso.slice(0, 10) : "never");

function button(parent, text, onClick) {
  const element = document.createElement("button");
  element.textContent = text;
  element.addEventListener("click", async () => {
    try {
      await onClick();
    } catch (err) {
      $("status").textContent = `${text} failed: ${err.message}`;
    }
  });
  parent.appendChild(element);
}

// Fills a token table; `path` is the collection the tokens belong to.
async function showTokens(list, path, afterRevoke) {
  const tokens = await api("GET", path);
  list.replaceChildren();
  for (const t of tokens) {
    const row = document.createElement("tr");
    if (t.revoked_at) row.className = "revoked";
    cell(row, t.name);
    cell(row, `${t.token_prefix}…`);
    cell(row, t.scope);
    cell(row, day(t.expires_at));
    cell(row, day(t.last_used_at));
    const actions = cell(row, "");
    if (!t.revoked_at) {
      button(actions, "Revoke", async () => {
        await api("DELETE", `${path}/${t.id}`);
        await afterRevoke();
      });
    }
    list.appendChild(row);
  }
}

const refresh = () => showTokens($("list"), "/api/v1/me/tokens", refresh);

// The service account whose tokens are shown.
let selected = null;
const accountsPath = () => `/api/v1/orgs/${$("svc-org").value}/service-accounts`;

async function showAccount(account) {
  selected = account;
  $("svc-detail").hidden = !account;
  $("svc-created").hidden = true;
  if (!account) return;
  $("svc-title").textContent = `Tokens of ${account.email}`;
  const path = `${accountsPath()}/${account.user_id}/tokens`;
  await showTokens($("svc-tokens"), path, async () => {
    await showAccount(account);
    await refreshAccounts(false);
  });
}

async function refreshAccounts(reset) {
  const accounts = await api("GET", accountsPath());
  const list = $("svc-list");
  list.replaceChildren();
  for (const account of accounts) {
    const row = document.createElement("tr");
    cell(row, account.email);
    cell(row, account.display_name || "");
    cell(row, String(account.active_tokens));
    const actions = cell(row, "");
    button(actions, "Tokens", () => showAccount(account));
    button(actions, "Delete", async () => {
      if (!confirm(`Delete ${account.email}? Its tokens stop working at once.`)) return;
      await api("DELETE", `${accountsPath()}/${account.user_id}`);
      await refreshAccounts(true);
    });
    list.appendChild(row);
  }
  if (reset) await showAccount(null);
}

// Shown to admins of at least one workspace.
async function showServiceAccounts(memberships) {
  const select = $("svc-org");
  const seen = new Set();
  for (const m of memberships) {
    if (m.org_role !== "admin" || seen.has(m.org_id)) continue;
    seen.add(m.org_id);
    const option = document.createElement("option");
    option.value = m.org_id;
    option.textContent = `${m.org_name} (${m.org_slug})`;
    select.appendChild(option);
  }
  if (seen.size === 0) return;
  $("service").hidden = false;
  select.addEventListener("change", () => refreshAccounts(true).catch(report("Could not list service accounts")));
  await refreshAccounts(true);
}

const report = (what) => (err) => {
  $("status").textContent = `${what}: ${err.message}`;
};

$("svc-create").addEventListener("submit", async (event) => {
  event.preventDefault();
  const form = new FormData(event.target);
  const body = { name: form.get("name") };
  if (form.get("display_name").trim()) body.display_name = form.get("display_name");
  try {
    const account = await api("POST", accountsPath(), body);
    event.target.reset();
    await refreshAccounts(false);
    await showAccount(account);
  } catch (err) {
    report("Could not create the service account")(err);
  }
});

$("svc-token").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (!selected) return;
  const form = new FormData(event.target);
  const account = selected;
  try {
    const created = await api("POST", `${accountsPath()}/${account.user_id}/tokens`, {
      name: form.get("name"),
      scope: form.get("scope"),
      expires_in_days: Number(form.get("days")),
    });
    await showAccount(account);
    $("svc-token-value").textContent = created.token;
    $("svc-created").hidden = false;
    await refreshAccounts(false);
  } catch (err) {
    report("Could not create token")(err);
  }
});

$("create").addEventListener("submit", async (event) => {
  event.preventDefault();
  const form = new FormData(event.target);
  try {
    const created = await api("POST", "/api/v1/me/tokens", {
      name: form.get("name"),
      scope: form.get("scope"),
      expires_in_days: Number(form.get("days")),
    });
    $("token").textContent = created.token;
    $("created").hidden = false;
    await refresh();
  } catch (err) {
    $("status").textContent = `Could not create token: ${err.message}`;
  }
});

async function main() {
  const params = new URLSearchParams(location.search);
  // Remove the one-time code from the address bar and history.
  history.replaceState(null, "", location.pathname);
  const error = params.get("error");
  const code = params.get("code");
  if (error) {
    $("status").textContent = ERRORS[error] || "Sign-in failed.";
    $("signin").hidden = false;
    return;
  }
  if (!code) {
    $("status").textContent = "Sign in to manage your access tokens.";
    $("signin").hidden = false;
    return;
  }
  try {
    session = (await api("POST", "/api/v1/auth/exchange", { code })).access_token;
    const me = await api("GET", "/api/v1/me");
    $("status").textContent = `Signed in as ${me.email}.`;
    $("tokens").hidden = false;
    await refresh();
    await showServiceAccounts(me.memberships).catch(report("Could not list service accounts"));
  } catch (err) {
    $("status").textContent = "The sign-in link expired or was already used. Please sign in again.";
    $("signin").hidden = false;
  }
}

main();
