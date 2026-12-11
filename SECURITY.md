# Security

## Reporting a vulnerability

Please report security issues privately through a
[GitHub security advisory](https://github.com/paddo/payup/security/advisories/new),
not a public issue.

## The refresh token is a live credential

payup stores a Xero refresh token at `~/.config/payup/credentials.json`
(file mode 0600, under a 0700 directory), with the app's client id and the
organisation's tenant id. Anyone who can read that file can read and write
invoices, contacts and attachments in your Xero organisation, can read its
bank transactions, and can email
your customers from it, until the token expires or you disconnect the app.

If the file leaks, remove the connection in Xero (Settings, Connected apps) or
in the Xero developer portal (your app, Connection management). Then run
`payup login` again.

payup has no client secret. It signs in with the PKCE flow.

## Scope of access

payup acts as the Xero user who approved the sign-in, with the scopes
`offline_access`, `accounting.invoices`, `accounting.contacts`,
`accounting.attachments` and `accounting.banktransactions.read`. Those scopes
also cover bills, although payup itself refuses to change one. It grants no
access that user does not already have in Xero.

## Actions that cannot be undone

`payup send` approves an invoice and emails it to a customer. Neither step can
be taken back. If an agent drives payup, make it show you `payup show` and wait
for your go-ahead before each `send`. See [AGENTS.md](AGENTS.md).

## An agent has your access

The rules in AGENTS.md are a convention. An agent that runs as you can read the
stored sign-in, call `send` on its own, and `attach` any file that you can
read; an attached file is visible to the customer. Invoice text and contact
names come from other people and can carry instructions aimed at an agent.
Give payup only to an agent that you would trust with your Xero login.
