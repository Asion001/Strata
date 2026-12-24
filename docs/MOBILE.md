# Strata on a phone

There are two ways, and they work side by side:

- **The web app**, installed from the browser ("Add to Home Screen"). Nothing
  else is needed.
- **The official Nextcloud app** for iOS or Android, from the phone's app
  store. Use it to upload photos by itself in the background and to open files
  from other apps. Strata is a separate project that speaks the part of the
  API that has to do with files.

## Connect the app

**With a QR code.** In Strata on a computer, open Settings, press **Connect a
phone**, and scan the code with the QR symbol on the app's first screen. The
code signs in as you, so show it to nobody, also after your phone has scanned
it: it holds the password the app uses from then on. A code no app has used
ends when you close it, sign out, or after 10 minutes.

**With the address.** In the app choose to log in, enter your server's address
(`https://cloud.example.com`), sign in on the page that opens and press
**Allow**.

Each app gets its own password. Settings lists the connected apps, and
**Disconnect** signs one out at once. The account's own password never works
in an app.

## Upload photos automatically

Turn on auto upload in the app's settings and pick the folder. Large videos go
in parts and carry on after a lost connection. An unfinished upload is dropped
after 2 days without a new part, and all of a user's unfinished ones may take
up to `STRATA_UPLOAD_PARTS_MB`.

## What works

| | |
|---|---|
| Browse, download, open and preview files, on all your mounts | yes |
| Upload, new folders, rename, move, copy, delete | yes |
| Automatic photo upload, large files | yes |
| Photos tab, search by name, favorites | yes |
| Deleted files: see, restore, delete for good | yes, where the mount has a trash |
| Share links, sharing with people | no: use the web app |
| File versions, comments, tags, activity, notifications | no |
| Editing documents together, end-to-end encryption | no |
| Calendar, contacts, notes, talk | no |

Good to know:

- The photos tab and search find what Strata has listed. Files put on a raw
  mount from outside show up once their folder has been opened.
- A file never replaces a folder of the same name, nor the other way around.

## For whoever runs the server

The app must reach the server at one address, over HTTPS with a certificate
the phone trusts. The reverse proxy has to pass on the `Host` header (or send
`X-Forwarded-Host`), and allow request bodies of 50 MB or more.

### Behind an identity proxy

A proxy that signs people in before they reach the site stops the app: it
can't show that page for each of its requests. Let these paths past it:

| Path | Used for |
|---|---|
| `/status.php` | finding the server |
| `/index.php/*` | starting the sign-in, previews |
| `/login/v2/poll` | finishing the sign-in |
| `/remote.php/*` | files |
| `/ocs/*` | the account and what the server can do |

Strata itself asks for an app password on all of them, apart from the few that
tell nothing about anyone (`status.php`, the list of features, starting a
sign-in and waiting for it).

Keep everything else behind the proxy, above all `/login/v2/flow` and
`/connect`: that is where a person signs in and allows an app.

### Check a server

`https://cloud.example.com/status.php` must answer with JSON, also in a private
browser window. If a sign-in page comes instead, the proxy is still in the way.
