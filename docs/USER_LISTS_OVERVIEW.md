# Import Lists & Multi-User Visibility — Plain-Language Overview

> **Audience:** Product reviewers, testers, and non-technical contributors.  
> **For engineering details:** See [USER_LISTS_TECH_SPEC.md](./USER_LISTS_TECH_SPEC.md).

---

## The Problem We're Solving

Most people start Marquee as a **solo user** (just the admin). They connect a few lists — Trakt, MDBList, Plex, TMDB, Letterboxd, AniList, Simkl, MyAnimeList, or RSS/JSON — and expect them to just show up across the app.

Things get tricky the moment you invite **a second user** (a partner, family member, or friend):
- You probably don't want your personal Trakt or Letterboxd list suddenly showing up on your friend's home screen by accident.
- At the same time, you *might* want curated server lists (like *"Oscar Winners"* or *"Trending 4K"*) shared with everyone — while letting each person hide lists they don't care about (e.g., hiding an Anime list).
- And other users should be able to connect **their own** lists from any supported provider on their own settings page — without needing admin access.

---

## How It Works (Simple Version)

### 1. Solo Mode (Just the Admin)
When there is only **1 user** on the server:
- The admin sets up Import Lists in **Settings → Import Lists** like normal.
- Any list with **Show on Discover** turned on appears across the app automatically.
- No extra toggles, no "personal vs. global" clutter.

---

### 2. The Moment a Second User Joins (The Transition Banner)
As soon as a second user account exists on the server (and the admin already has global Import Lists):
- **Safety-first default:** Existing global admin lists are **not** automatically exposed to the new user until the admin makes a choice.
- The admin sees a **one-time banner** on **Settings → Import Lists** (and a quick note when creating/inviting the first non-admin user):

  > **You now have multiple users — how should your global Import Lists be shared?**
  > - **Share all with everyone** — All users can see your global lists (and can hide any they don't want).
  > - **Keep private (Admin only)** — Global lists stay hidden from other users (they can still run in the background for auto-downloading/requests).
  > - **Choose per list** — Toggle visibility on each list individually.

Once the admin picks an option, the banner goes away permanently. They can always change individual lists later.

---

### 3. Per-User Lists (On Every User's Own Settings Page)
Every user (including the admin, if they want personal lists separate from server lists) gets a single **My Lists** section on their **User Settings / Profile** page — folding in personal watchlists (Plex, Trakt, MDBList) alongside custom lists so there's only one place to connect accounts and manage lists:
- **Every provider available in Import Lists works here too:** Trakt, MDBList, Plex, TMDB, Simkl, AniList, MyAnimeList, Letterboxd, and Custom JSON/RSS.
- **One-click OAuth** (via the Marquee Relay) for OAuth providers (Trakt, Plex, TMDB, Simkl, AniList, MyAnimeList), or paste a personal **API key / public URL** (MDBList, Letterboxd, RSS/JSON).
- **Private by default:** A user's personal lists are only visible to that user.
- **What a personal list can do:**
  - **Browse only** — Shows up as a shelf on their Discover page so they can browse and click *Request* manually.
  - **Auto-request** — Automatically submits requests for new items on the list, still obeying the user's normal request limits and approval rules (never bypassing admin approval unless they already have auto-approve).
  - *(Personal lists can never directly auto-download/add to the library — that stays an admin-only capability.)*

---

### 4. Show / Hide Control for Everyone
Every user has simple **Show / Hide** control over what appears on their Discover page:
- **On your own lists:** Toggle **Show / Hide** anytime. A hidden list still runs in the background (for example, an auto-request or auto-download list) without cluttering your Discover screen.
- **On shared Admin lists:** Regular users can click **Hide** on any shared server list they aren't interested in (for example, hiding *"Seasonal Anime"*). That only hides it for them — it doesn't affect anyone else.

---

### 5. Admin Controls (Optional Guardrails)
Admins stay in full control of multi-user servers:
- **Per-role toggle:** Admins can allow or disable **Personal Import Lists** per role (for example, letting trusted family members connect their own lists while keeping a "Guest" role browse-only).
- **Global list visibility:** Admins can flip any global list between **Shared with all users** and **Admin only** at any time, or keep a global list running purely in the background (`Show on Discover: Off`).

---

## Quick Comparison: Solo vs. Multi-User

| Scenario | Admin Global Lists | Other Users' Lists | What Users See on Discover |
| :--- | :--- | :--- | :--- |
| **1 user (Admin only)** | Visible across the app by default | N/A | Built-in shelves + Admin's visible lists |
| **2+ users (Before banner choice)** | Safe default: Admin-only until chosen | Available on each user's Settings page (if role allows) | Built-in shelves + user's own visible lists |
| **2+ users (After banner choice)** | Shared or Admin-only (global or per-list) | Available on each user's Settings page (if role allows) | Built-in shelves + Shared Admin lists (minus any they hid) + their own visible lists |

---

## Decisions Locked In
1. **Default on first extra user:** Hidden / private (`Admin only`) by default for privacy until the admin explicitly chooses to share via the banner or per-list toggle.
2. **Watchlists folded into My Lists:** Fold existing per-user Watchlist cards (Plex, Trakt, MDBList) into **My Lists** so every user has a single place on their Settings page to connect accounts and manage lists.
3. **Max personal lists per user:** Default cap set to **15** personal lists per user.
