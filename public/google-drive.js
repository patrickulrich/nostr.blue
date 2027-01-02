/**
 * nostr.blue Google Drive Backup Bridge
 *
 * Provides encrypted private key backup to Google Drive appDataFolder.
 * Uses Google Identity Services (GIS) for OAuth and Drive REST v3 for storage.
 *
 * Setup: https://console.cloud.google.com/
 * 1. Create OAuth 2.0 Client ID (Web application)
 * 2. Add authorized origins for your domain + localhost:8080
 * 3. Enable Google Drive API
 * 4. Configure OAuth consent screen with drive.appdata scope
 */
window.nostrBlueDrive = {
  CLIENT_ID:
    "665414552910-b0b9mu4guac4bk9hdoc751uqqmd6irum.apps.googleusercontent.com",
  SCOPE: "https://www.googleapis.com/auth/drive.appdata openid",
  DRIVE_FILES_URL: "https://www.googleapis.com/drive/v3/files",
  TOKENINFO_URL: "https://oauth2.googleapis.com/tokeninfo",
  BACKUP_PREFIX: "nostrblue_backup_",
  BACKUP_SUFFIX: ".bin",
  GIS_URL: "https://accounts.google.com/gsi/client",
  // Hosts allowed to receive the resumable-upload PUT. The session URI
  // arrives in a response `Location` header, so it is validated strictly
  // against these exact Google Drive API hosts (`D8`).
  UPLOAD_HOSTS: ["www.googleapis.com", "upload.googleapis.com"],

  tokenClient: null,
  _gisLoaded: false,
  _gisLoadPromise: null,
  _pendingTokenPromise: null,

  // True only for an https URL on an allowlisted Google API host, with no
  // embedded credentials and no port other than the default.
  _isAllowedUploadUrl(rawUrl) {
    let u;
    try {
      u = new URL(rawUrl);
    } catch (_) {
      return false;
    }
    if (u.protocol !== "https:") return false;
    if (u.username || u.password) return false;
    if (u.port && u.port !== "443") return false;
    const host = u.hostname.toLowerCase();
    return this.UPLOAD_HOSTS.includes(host);
  },

  async _loadGIS() {
    if (this._gisLoaded) return;
    if (this._gisLoadPromise) return this._gisLoadPromise;
    this._gisLoadPromise = new Promise((resolve, reject) => {
      const script = document.createElement("script");
      script.src = this.GIS_URL;
      script.onload = () => {
        this._gisLoaded = true;
        resolve();
      };
      script.onerror = () => {
        this._gisLoadPromise = null;
        reject(new Error("Failed to load Google Identity Services"));
      };
      document.head.appendChild(script);
    });
    return this._gisLoadPromise;
  },

  async _initTokenClient() {
    await this._loadGIS();
    if (this.tokenClient) return;
    this.tokenClient = google.accounts.oauth2.initTokenClient({
      client_id: this.CLIENT_ID,
      scope: this.SCOPE,
      callback: "",
      error_callback: "",
    });
  },

  async _getAccessToken() {
    if (this._pendingTokenPromise) {
      return this._pendingTokenPromise;
    }
    const pending = (async () => {
      await this._initTokenClient();
      return await new Promise((resolve, reject) => {
        let settled = false;
        this.tokenClient.callback = (resp) => {
          if (settled) return;
          settled = true;
          if (resp.error) {
            reject(new Error(resp.error));
            return;
          }
          resolve(resp.access_token);
        };
        this.tokenClient.error_callback = (err) => {
          if (settled) return;
          settled = true;
          const msg =
            (err && (err.message || err.type)) ||
            "Google sign-in popup closed or failed";
          reject(new Error(msg));
        };
        this.tokenClient.requestAccessToken({ prompt: "consent" });
      });
    })();
    this._pendingTokenPromise = pending;
    try {
      return await pending;
    } finally {
      if (this._pendingTokenPromise === pending) {
        this._pendingTokenPromise = null;
      }
    }
  },

  async signIn() {
    const accessToken = await this._getAccessToken();
    const body = new URLSearchParams({ access_token: accessToken });
    const resp = await fetch(this.TOKENINFO_URL, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: body.toString(),
    });
    if (!resp.ok) throw new Error("Failed to get token info");
    const info = await resp.json();
    if (!info.sub) throw new Error("No sub claim in token info");
    // The token must have been issued to THIS app's OAuth client. Without
    // the audience check, any Google-issued access token that reaches this
    // code would be accepted and its `sub` bound to our backup namespace.
    if (info.aud !== this.CLIENT_ID) {
      throw new Error("Token was not issued to this app's OAuth client");
    }
    return { sub: info.sub, accessToken: accessToken };
  },

  async list(accessToken) {
    const query = `name contains '${this.BACKUP_PREFIX}'`;
    const allFiles = [];
    let pageToken = null;
    const MAX_PAGES = 20;
    for (let page = 0; page < MAX_PAGES; page++) {
      let url = `${this.DRIVE_FILES_URL}?spaces=appDataFolder&q=${encodeURIComponent(query)}&orderBy=modifiedTime%20desc&fields=nextPageToken,files(id,name,modifiedTime)&pageSize=100`;
      if (pageToken) {
        url += `&pageToken=${encodeURIComponent(pageToken)}`;
      }
      const resp = await fetch(url, {
        headers: { Authorization: `Bearer ${accessToken}` },
      });
      if (!resp.ok) throw new Error(`Drive list failed: ${resp.status}`);
      const data = await resp.json();
      for (const f of data.files || []) {
        allFiles.push({
          fileId: f.id,
          name: f.name,
          modifiedTime: f.modifiedTime || "",
        });
      }
      pageToken = data.nextPageToken || null;
      if (!pageToken) break;
    }
    allFiles.sort((a, b) => (b.modifiedTime || "").localeCompare(a.modifiedTime || ""));
    return allFiles;
  },

  async upload(accessToken, npub, payload) {
    const filename = this.BACKUP_PREFIX + npub + this.BACKUP_SUFFIX;

    let oldFileIds = [];
    try {
      const existing = await this.list(accessToken);
      oldFileIds = existing
        .filter((f) => f.name === filename)
        .map((f) => f.fileId);
    } catch (e) {
      console.warn("[nostrBlueDrive] Failed to list existing backups:", e);
    }

    const metadata = JSON.stringify({
      name: filename,
      parents: ["appDataFolder"],
    });

    // Step 1: Start resumable upload session
    const initResp = await fetch(
      "https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable",
      {
        method: "POST",
        headers: {
          Authorization: `Bearer ${accessToken}`,
          "Content-Type": "application/json; charset=UTF-8",
          "X-Upload-Content-Type": "application/octet-stream",
        },
        body: metadata,
      }
    );
    if (!initResp.ok) {
      const text = await initResp.text();
      throw new Error(`Drive upload init failed: ${initResp.status} ${text}`);
    }

    const uploadUrl = initResp.headers.get("Location");
    if (!uploadUrl) {
      throw new Error("Drive upload init returned no Location header");
    }
    // The session URI is server-supplied; never PUT the backup body to a
    // host outside the Google allowlist.
    if (!this._isAllowedUploadUrl(uploadUrl)) {
      throw new Error("Drive upload session URL is not on an allowed Google host");
    }

    // Step 2: Upload content to the resumable URL
    const resp = await fetch(uploadUrl, {
      method: "PUT",
      headers: {
        "Content-Type": "application/octet-stream",
      },
      body: payload,
    });
    if (!resp.ok) {
      const text = await resp.text();
      throw new Error(`Drive upload failed: ${resp.status} ${text}`);
    }

    const failedDeletes = [];
    for (const oldId of oldFileIds) {
      try {
        await this._rawDelete(accessToken, oldId);
      } catch (e) {
        console.warn("[nostrBlueDrive] Failed to delete old backup:", e);
        failedDeletes.push(`${oldId}: ${e && e.message ? e.message : String(e)}`);
      }
    }
    if (failedDeletes.length > 0) {
      throw new Error(
        `New backup uploaded, but failed to delete ${failedDeletes.length} previous backup(s): ${failedDeletes.join("; ")}`
      );
    }
  },

  async download(accessToken, fileId) {
    // `fileId` reaches a URL path: encode it so a crafted id cannot alter
    // the path or inject query parameters.
    const url = `${this.DRIVE_FILES_URL}/${encodeURIComponent(fileId)}?alt=media`;
    const resp = await fetch(url, {
      headers: { Authorization: `Bearer ${accessToken}` },
    });
    if (!resp.ok) throw new Error(`Drive download failed: ${resp.status}`);
    return await resp.text();
  },

  async delete(accessToken, fileId) {
    await this._rawDelete(accessToken, fileId);
  },

  async _rawDelete(accessToken, fileId) {
    const url = `${this.DRIVE_FILES_URL}/${encodeURIComponent(fileId)}`;
    const resp = await fetch(url, {
      method: "DELETE",
      headers: { Authorization: `Bearer ${accessToken}` },
    });
    if (!resp.ok) {
      throw new Error(`Delete failed: ${resp.status}`);
    }
  },
};
