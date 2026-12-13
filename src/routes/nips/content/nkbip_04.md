<!-- NKBIP-04: current text of event ab98e31246223f187339ff675e53c58195d498fcfdde8d6e8993a96959255ab8 (kind 30817, d=nkbip-04); fetched from relays 2026-12-01. Reference in registry.rs `event`. -->
# Public/Private Directories

This NKBIP-04 spec describes a Nostr directory system, modeled after kind `30040` publication indexes and inspired by UNIX directories.

> **UNIX directory system**
>
> On UNIX, a directory is a list of names that point at files. Some of those files are themselves directories, so the lists nest into a tree. Opening a directory "folder" means reading that list; a nested directory is just another name in that list.

Kind `30045` is that list on Nostr. It uses a similar structure as a `30040` from [[NKBIP-01]]: `content` empty by default (ciphertext only for private members), a `d` tag, a `title` tag, and child `a` / `e` tags. Nested directories are 30045s listed among those `a` tags.

## Directory Event

### Kind `30045` MUST

* contain a `d` tag unique for kind + pubkey, normalized to a [[NIP-54]] style slug. This is the directory ID.
* not refer to themselves with `a` / `e` tags

### MAY

* have zero or more child tags, using the standard [[NIP-01]] tag format, followed by an optional, human-readable label
* contain a `title` tag, the display name shown on the directory
* contain _private members_ (files and directories) as ciphertext in the `content` field, analogous to [[NIP-51]]

### Further hints

* Use `a` tags for addressable children and subdirectories.
* Use `a` tags without d-tags for replaceable events, such as profile kind `0`.
* Use `e` tags for events that are not replaceable (e.g. external files or short text notes).
* Any kind MAY be a child. A kind `30045` child is a subdirectory.
* Tag order is the default display order, but your client may choose to display them in a different order or allow sorting by the label or created_at timestamp.
* Private members are a JSON array of a/e tags (same shape as public child tags), stringified and NIP-44-encrypted to the author, stored in `content`. Public directories keep `content` empty.

### Example of a public directory

```json
{
  "kind": 30045,
  "pubkey": "f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca",
  "content": "",
  "tags": [
    ["d", "planning-2026"],
    ["title", "Alice's Spring 2026 Planning"],
    ["a", "30045:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:planning-january", "wss://relay.example.com", "January"],
    ["a", "30045:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:planning-february", "wss://relay.example.com", "February"],
    ["a", "30045:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:planning-march", "wss://relay.example.com", "March"],
    ["a", "30045:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:planning-april", "wss://relay.example.com", "April"],
    ["e", "5c83da77af1dec6d7289834998ad7aafbd9e2191396d75ec3cc27f5a77226f36", "wss://relay.example.com", "f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca", "Spring Overview"],
    ["a", "0:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:", "wss://relay.example.com", "My vacation profile"]
  ]
}
```

### Example of a mixed public/private directory

```json
{
  "kind": 30045,
  "pubkey": "f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca",
  "content": "<nip44-ciphertext>",
  "tags": [
    ["d", "work"],
    ["title", "Work"],
    ["a", "30040:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:public-report", "wss://relay.example.com", "Public report"]
  ]
}
```

After NIP-44 decryption, `content` is:

```json
[["a","30045:f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca:secret-drafts","wss://relay.example.com","Secret drafts"],["e","5c83da77af1dec6d7289834998ad7aafbd9e2191396d75ec3cc27f5a77226f36","wss://relay.example.com","f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca","Private note"]]
```

### A simple example structure

 * /root
 * /root/media
 * /root/media/images
 * /root/media/music
 * /root/media/videos
 * /root/my-book-collection
 * /root/documents
 * /root/documents/specifications
 * /root/documents/wiki-pages
 * /root/documents/articles
 * /root/documents/articles/recipes
 * /root/documents/notes
 * /root/web-bookmarks

## Client Recommendations

* Walk nested directories with a cycle/depth guard.
* Refer to external files with kind `1063` file metadata events.
* Link to websites with kind `39701` web bookmarks.
* Render directories in GUIs as a tree of directory and file icons, but differentiate between Nostr-native events and external files that are merely referenced in an event.
* If the client can’t decrypt/handle private members, leave `content` unchanged on replace. A replace with empty `content` deletes any private members in that directory.
* Public tags + private decrypted tags together are the full directory member list. If you cannot decrypt `content`, then show public members only.
* When creating the first directory for a npub, also create a `root` directory and place the new directory inside of it. They can delete the root, if they want, afterward.
