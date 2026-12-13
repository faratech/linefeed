# Privacy Policy — Linefeed

**Publisher:** Fara Technologies LLC  
**Product:** Linefeed  
**Repository / Support:** https://github.com/faratech/linefeed/issues  

## 1. No Publisher Telemetry
Linefeed does not collect, track, or transmit usage analytics, crash telemetry, or personal data to Fara Technologies LLC.

## 2. Local Data Persistence
Linefeed stores the following data locally on your device:
- **Account and connection settings** (server addresses, ports, TLS preferences, nicknames, and channel lists)
- **Chat logs, message journals, and drafts**
- **Searchable SQLite message archive** for local history search
- **Temporary session snapshots** used when restarting to apply an update (deleted after startup)

## 3. Credential Handling
Server passwords, SASL/NickServ credentials, and optional custom upload-provider credentials (username/bearer token) are stored locally on your device in your user configuration. They are never sent to Fara Technologies LLC and are transmitted only to the specific IRC server or HTTPS upload provider you configure.

## 4. Network Transmission (IRC)
Linefeed connects directly to the IRC servers and bouncers you configure (over TLS when enabled) and transmits your authentication credentials, messages, and presence information solely to those servers. Those third-party networks are governed by their respective operators' privacy policies.

## 5. Third-Party File Upload Providers
Linefeed never uploads files automatically. When you explicitly initiate a file upload, the selected file (and any configured upload-provider authentication) is transmitted over HTTPS directly to the IRC network's `FILEHOST` endpoint or your configured custom upload provider.

## 6. Automatic Update Checks
Release builds periodically check GitHub Releases (`github.com/faratech/linefeed`) at launch and once every 24 hours to check for and download signed updates. You can disable automatic updates in **Settings → About**.

## 7. Data Retention and Deletion
All persisted settings, credentials, chat logs, drafts, and SQLite history remain locally on your device under your control. You can remove them at any time by clearing history/settings or deleting Linefeed's local application data directory.

## 8. Contact
For privacy or support questions, please open an issue at https://github.com/faratech/linefeed/issues.
