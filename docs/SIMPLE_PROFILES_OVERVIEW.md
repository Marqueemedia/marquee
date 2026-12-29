# Simple Quality Profiles 2.0 — Plain-Language Overview

> **Audience:** Product reviewers, UI/UX designers, testers, and non-technical contributors.  
> **For engineering details:** See [SIMPLE_PROFILES_TECH_SPEC.md](./SIMPLE_PROFILES_TECH_SPEC.md).

---

## The Goal: TRaSH Guides, Dictionarry & SeaDex Quality — Without the Homework

Most people want the *outcome* of **TRaSH Guides**, **Dictionarry / Profilarr**, and **SeaDex**:
- Crisp video that direct-plays cleanly without green/purple Dolby Vision tint or broken transcoding.
- No fake uploads, hardcoded subtitles, 3D rips, unsubbed raw anime, or ultra-blurry micro-encodes.
- Smart upgrades when a meaningfully better release drops — without re-downloading the same show four times a week or accidentally pulling a 70 GB Blu-ray Remux.
- Sensible handling across **Movies**, **Weekly Prestige TV**, **Daily Talk/News Shows**, **Anime Series**, **Anime Movies**, **Foreign/Subtitled Shows**, and **Kids & Family** libraries.

Traditionally, getting there in the *Arr ecosystem required syncing dozens of Custom Formats, tuning `+1500` / `-10000` score thresholds, calculating `MB/min` bitrate tables, and even running separate Sonarr/Radarr instances just so Anime and Live-Action rules wouldn't break each other.

**Simple Quality Profiles 2.0** makes this a **100% user-facing, smart-defaults experience**:
1. **Works out of the box** with clean, Simple-first starter profiles auto-assigned when you create a library.
2. **Speaks plain English** (Screen, Audio, Household Language, Storage Budget, and When to Stop Upgrading) — while applying TRaSH's codec "Golden Rule", Dictionarry/TRaSH bad-group feeds, high-bitrate streaming master preferences, and SeaDex anime rankings automatically under the hood.
3. **Never locks power users in:** Any Simple profile can be cloned into a full Custom Format profile (**Clone to Advanced**) in one click, or paired alongside synced TRaSH / Dictionarry / Profilarr profiles.

---

## How It Works Across the User Journey

### 1. Clean Out-of-the-Box Profiles & Smart Library Defaults

On a fresh Marquee v2.0 install, users are no longer dropped into a cluttered list of overlapping Simple and Advanced profiles with `None` selected on their libraries:

- **Seeded Simple Defaults (Fresh Installs):**
  - **Movies — 1080p** *(1080p WEB → 1080p Blu-ray encode, Smart Codec, Balanced sizes, no surprise Remuxes)*
  - **Movies — 4K HDR** *(1080p WEB → 4K Blu-ray encode, Hybrid DV/HDR10, Streaming Surround, TRaSH Quality sizes)*
  - **Watch ASAP (Movies)** *(Early theatrical/cam → upgrades automatically to clean 1080p WEB)*
  - **TV — Weekly 1080p** *(Air-night 720p/1080p → 1080p WEB, Smart Codec, Season Packs preferred)*
  - **TV — Daily & Broadcast** *(Fast HD 720p/1080p grab-once, zero delay, no upgrade churn)*
  - **Anime Presets** *(Auto-added the moment an Anime library is created: **Weekly Subbed**, **Subbed → Dual Audio Upgrade**, **Dub / Dual-Audio Only**, and **Archival / SeaDex Best**)*
- **Auto-Selected When Creating a Library:**
  - Creating a **Movies**, **TV Series**, or **Anime** library automatically preselects the matching Simple profile.
  - **TV Series** libraries also include an optional **Default Daily Show Profile** (preselected to **TV — Daily & Broadcast**), so late-night talk shows, news, and game shows automatically use Daily rules without manual babysitting.

---

### 1.5 High-Level `Movies` / `TV & Daily` / `Anime` Tabs (Never Mixed Together)

Because Marquee unifies Movies, TV, and Anime into a single application, dumping every profile and technical *Arr table into one mixed screen makes setup harder than it needs to be.

In Simple Profiles 2.0, opening **Settings → Quality & Profiles** leads with **high-level media tabs** right at the top:

1. **`Movies` Tab** — Shows **only** Movie profiles (Simple + any cloned/synced Movie Advanced profiles), a `+ New Movie Profile` button pre-locked to Movie templates, and the Movie Profile Studio & 2-hour Movie Simulator.
2. **`TV & Daily` Tab** — Shows **only** Weekly TV and Daily/Broadcast TV profiles, explains how TV libraries pair a **Weekly Default** with an automatic **Daily Show Default**, and opens the TV Profile Studio & 45-minute Episode Simulator.
3. **`Anime` Tab** — Houses the 4 Anime Series presets (`Weekly Subbed`, `Subbed → Dual Audio`, `Dub / Dual-Audio Only`, `Archival / SeaDex Best`) with a 1-click enable state if you haven't created an Anime library yet, plus a reminder that **Anime Movies** inside your regular `Movies` library are already handled automatically.
4. **`Community Sync` & `Advanced Rules` Tabs** — Keeps **TRaSH Guides / Dictionarry / Profilarr** sync and low-level engine tables (`Custom Formats`, `Global Size Table`, `Release & Delay`) one click away on the right side of the tab bar without cluttering everyday Movie & TV setup.

Movies and TV episodes also stay strictly tailored under the hood:

| Dimension | `Movies` Tab (`media_type = movie`) | `TV & Daily` Tab (`media_type = series`) |
| :--- | :--- | :--- |
| **Where They Appear** | Shown **only** in the `Movies` tab, Movie libraries, and `Add Movie` modals. | Shown **only** in the `TV & Daily` tab, TV Series libraries, and `Add Series` modals. |
| **Quality Ladder** | Theatrical-to-Disc ladder (`Early CAM/TS` → `SD/DVD` → `720p` → `1080p WEB` → `1080p Blu-ray` → `4K WEB` → `4K UHD Blu-ray` → `4K UHD Remux`). **No `HDTV` broadcast tiers.** | Broadcast-to-Streaming ladder (`SD/720p HDTV` → `720p WEB` → `1080p HDTV` → `1080p WEB` → `1080p Season Blu-ray` → `4K WEB` → `4K Blu-ray`), plus **Equal-Rank Fast HD** for Daily shows. **No `CAM/Telesync` tiers.** |
| **Default Target Cutoff** | Targets **`1080p Blu-ray`** / **`4K Blu-ray`** encode by default (upgrading streaming releases when the physical disc drops, while skipping 40–80 GB Remuxes unless opted in). | Weekly TV targets **`1080p WEB`** by default (since most modern shows are streaming-native or get boxsets a year later); Daily TV stops immediately after the **first clean 720p/1080p Fast HD** grab. |
| **Bitrate & File Size Math** | Calibrated around **2-hour theatrical films** (e.g. `2.2–14 GB` Balanced 1080p WEB, `10–36 GB` TRaSH 4K WEB). | Calibrated around **45-minute episodes** (`0.9–5.0 GB` Balanced 1080p WEB) + multi-episode/season-pack scaling and Daily missing-runtime tolerance. |
| **Ecosystem & Group Rules** | Prioritizes movie streaming masters (`Movies Anywhere [MA]`, `Sony Bravia Core [BCORE]`, `Apple TV+`), movie disc encoders (`FraMeSToR`, `CtrlHD`), and **automatic AniList Anime-Movie SeaDex awareness**. | Prioritizes TV streaming/broadcast groups (`NTb`, `FLUX`), `PROPER`/`REPACK` air-night fixes, and Daily fast-broadcast encoder exemptions (`SYNCOPY`, `MeGusta`, `mSD`). |
| **Medium-Specific Controls** | Shows **Movie Cut / Edition Preference** (`IMAX / Director's Cut / Extended` vs `Theatrical`); hides TV Season Pack controls. | Shows **Prefer Complete Season Packs** (Weekly TV) and **0-Delay Grab-Once Lifecycle** (Daily TV) + dual library defaults (**Weekly** + **Daily**); hides Movie Edition controls. |

---

### 2. Tailored Smart Defaults for Every Content Type

| Content Type | What Users Actually Want | How Simple Profiles 2.0 Handles It Automatically |
| :--- | :--- | :--- |
| **Movies (1080p / 4K)** | Great video & sound, upgrades from streaming to disc, no accidental 40–70 GB Remuxes unless collecting. | Applies the **Smart Codec Golden Rule** (H.264 for ≤1080p, HEVC for 4K), prefers high-bitrate streaming masters (`Apple TV+`, `Movies Anywhere`, `Amazon`, `Netflix`), keeps **Lossless Remuxes unchecked by default** (opt-in for Collectors), and upgrades within a tier for real jumps (`WEBRip SDR → WEB-DL HDR Atmos`). |
| **Anime Movies** *(in a regular Movies library)* | Best 10-bit Blu-ray/WEB encode (SeaDex) without needing a separate "Anime Movies" library. | Whenever a movie maps to AniList (e.g., *Suzume*, *Your Name*, *Spirited Away*), standard Movie Simple profiles **automatically become anime-aware**: allowing 10-bit HEVC at 1080p, blocking unsubbed `[RAW]` uploads, and boosting **SeaDex Best (`+3000`)**. Dedicated collectors also get an explicit **Anime Movies** starter template. |
| **Weekly / Prestige TV** | Watch clean 1080p/4K episodes on air night, grab full Season Packs for completed seasons. | Prefers `WEB-DL` from top streaming services over re-encoded `WEBRip`, upgrades early air-night drops if a much better HDR/Surround release follows, and prioritizes complete Season Packs when catching up. |
| **Daily / Broadcast TV** *(Talk, News, Game Shows)* | Watch tonight's episode right away; don't re-download 200+ disposable episodes three days later. | Groups `720p` and `1080p` HDTV & WEB into **one equal "Fast HD" target** (still picking `1080p WEB` first if multiple exist simultaneously), **bypasses quality-wait delays**, tolerates missing air-night episode runtimes, exempts fast TV encoders (`MeGusta`, `SYNCOPY`, `mSD`), and **stops upgrading immediately after grab**. |
| **Anime Series** | Clear choice between fast weekly subs, upgrading to Dual Audio later, waiting strictly for the English dub, or archival Blu-rays. | **4 one-click presets:**<br>1. **Weekly Subbed** *(fast simulcasts, blocks `[RAW]` & blocks Dub-only uploads)*<br>2. **Subbed → Dual Audio** *(watch subbed now, auto-upgrade to Dual Audio / BD later)*<br>3. **Dub / Dual-Audio Only** *(skips Japanese-only simulcasts until the dub drops)*<br>4. **Archival / SeaDex Best** *(SeaDex Best, 10-bit, FLAC, Uncensored, wider anime size bounds)* |
| **Foreign / International Titles** | Watch *Squid Game* or *Dark* in original Korean/German with softsubs — while still blocking random Russian or French dubs. | Compares releases against **both your Household Language and the title's Original Language**: welcomes original-language and Multi/Dual releases while automatically blocking unrelated 3rd-language dubs. |
| **Kids & Family** | Plays on every tablet/TV without transcoding, always in the household's spoken language, compact disk footprint. | Quick-Fill **Kids & Family** template sets `H.264 / Direct-Play Safe`, `Require Household Language Audio`, `Compact` storage limits, and `Stop once target quality is met`. |

---

### 3. A 100% Self-Contained Simple Profile Editor (Zero Global Surprises)

Previously, changing the Size Strategy (Step 1) or Bad-Groups Feed source (Step 4) inside a single Simple Profile silently overwrote global settings for *every* profile on the server. In Simple Profiles 2.0, **every control inside the Simple Profile Editor belongs strictly to the profile you are editing**:

1. **Step 1 — Storage & Size Strategy (Per-Profile):**
   - Pick **TRaSH Quality**, **Balanced**, **Compact (Space Saver)**, **Relaxed (Uncapped)**, or **Use Global Default** for *this* profile only.
   - Live GB/MB estimates adjust automatically for **2h Movies**, **45m Weekly TV**, **30–45m Daily TV**, or **24m Anime**, and TV/Anime curves match cleanly without false `CUSTOM` warnings.
2. **Step 2 — Quality Lifecycle, Remux Opt-In & Upgrade Rule:**
   - Click stages along the timeline to allow or skip qualities, with an explicit **Include Lossless Remuxes** toggle (off by default except on Collector/Archival presets).
   - Pick how preferences behave once your target quality stage is on disk:
     - **Upgrade for major improvements** *(upgrades once within target quality for big wins like `WEBRip → WEB-DL`, `SDR → HDR`, `Stereo → Surround/Atmos`, or `Favorite Group`, ignoring minor tie-breakers)*
     - **Stop once target quality is met** *(preferences break ties at search/grab time; afterwards only `PROPER` / `REPACK` / `v2` fixes upgrade)*
3. **Step 3 — Playback Compatibility, Audio & Household Language:**
   - **Video Codec:** `Smart (H.264 ≤1080p, HEVC 4K)` · `Any` · `Prefer HEVC / x265 (Smaller files)` · `Prefer H.264` · `H.264 Only`.
   - **HDR & Display:** `Prefer Dolby Vision / HDR10+ (with HDR10 fallback)` · `Prefer Any HDR (incl. DV-only)` · `Neutral` · `SDR Only (Block HDR & DV)`.
   - **AV1 Protection:** Independent `Block AV1` toggle.
   - **Audio Setup:** `Any Audio` · `Streaming Surround (DD+ Atmos / 5.1)` · `Home Theater Lossless (TrueHD Atmos / DTS:X first)` · `Stereo / Direct-Play Safe`.
   - **Household Language & Foreign Titles:** Choose any of 50+ Primary Languages + how foreign-language titles behave (*Original audio — block 3rd-language dubs*, *Prefer Dub / Multi*, *Require My Language Audio*, or *Any*).
4. **Step 4 — Smart Blocklist, Favorite Groups & Editions:**
   - **Context-Aware Bad-Groups Toggle:** Uses the synced TRaSH / Dictionarry bad-group list (configured globally under **Community Sync**), while **automatically exempting reputable compact-x265 and fast-TV encoders** (`QxR`, `Tigole`, `PSA`, `MeGusta`, `SYNCOPY`, `mSD`) whenever the profile uses `Compact`, `Prefer HEVC`, or `Daily / Broadcast` — unless you explicitly put a group in `Extra Avoid Groups`.
   - **Movie Edition Preference (Optional):** `Any Cut`, `Prefer Special / IMAX / Director's Cut / Extended`, or `Prefer Theatrical`.

---

### 4. Interactive Live Simulator & "Upgrade Journey" Preview

On the right side of the editor, users can verify *why* Marquee picks or blocks releases before saving:
- **Step-by-Step Upgrade Journey:** Shows the exact real-world lifecycle (e.g., *"1. Grabs 1080p WEBRip on release night → 2. Upgrades to 4K Apple TV+ DV/HDR10 Atmos WEB-DL → 3. Cutoff Met — skips 68 GB 4K Remux"*).
- **One-Click Scenario Switcher:** Test the profile instantly against **Standard Releases**, **Daily Show Airings**, **Foreign Title (*Squid Game* · Korean)**, or **Anime Movie (*Suzume*)**, or paste any custom release name and file size.

---

### 5. Smart Profile Switching, Graduating to Advanced & Importing TRaSH / Dictionarry / Profilarr

- **In `Add Title`:** Switching **Series Type** to `Daily` (or selecting a talk/news series detected as Daily) automatically switches the Quality Profile dropdown to your library's Daily profile (**TV — Daily & Broadcast**), with full freedom to override it manually.
- **How Users Get TRaSH Guides, Dictionarry & Profilarr (In Plain English):**
  - **Path 0 — Stay in Simple Mode (Most Households):** You don't have to import anything. Simple Profiles 2.0 already bakes in the core TRaSH/Dictionarry/SeaDex protections (Codec Golden Rule, DV tint guard, streaming masters, live bad-group blocklist, and SeaDex anime rankings).
  - **Path 1 — 1-Click Built-In Catalog Import (Right Inside `Movies` / `TV & Daily` / `Anime`):** Click **`Import TRaSH / Dictionarry…`** on any media tab, toggle between **Dictionarry / Profilarr** or **TRaSH Guides**, check the profiles you want (e.g. `2160p Quality`, `HD Bluray + WEB`), optionally check **Keep Auto-Synced**, and click **Import**. Marquee fetches the profile and every Custom Format it needs (no GitHub URLs, YAML files, or extra Docker containers required) and places it directly into your `Movies`, `TV & Daily`, or `Anime` tab.
  - **Path 2 — Scheduled Background Auto-Sync:** Enabled sync sources check Dictionarry / TRaSH on a schedule automatically (with your choice of *Overwrite*, *Update Custom Formats Only*, or *Preserve My Local Score Tweaks*).
  - **Path 3 — Paste Any Single YAML or JSON:** Paste a shared Profilarr `.yml` or TRaSH `.json` from Discord/Reddit into **Direct Paste Import** under `Community Sync`.
  - **Path 4 — External Profilarr / Recyclarr Push (Optional):** Already run external Profilarr or Recyclarr in Docker? Point it at Marquee's built-in Radarr (`http://<marquee>:9898/radarr`) and Sonarr (`http://<marquee>:9898/sonarr`) endpoints with a 1-click scoped API key — pushed profiles land automatically in `Movies` or `TV & Daily`.
- **Graduating a Simple Profile (`Clone to Advanced`):** Clicking **Clone to Advanced** on any Simple Profile creates an editable Advanced copy with real Custom Formats, scores, and tier size limits translating 100% of your Simple settings.

---

## Decisions Locked In
1. **Simple-first fresh installs:** Seed curated Simple profiles only on new installs, preselect them when creating libraries, and preserve existing RC users' saved profiles untouched.
2. **Per-profile size strategies:** Scope size presets per Simple profile across Movies, Weekly TV, Daily TV, and Anime curves (with `Inherit Global` available).
3. **Context-aware bad-group exemptions:** Automatically allow reputable compact-x265 / fast-TV groups on `Compact`, `Prefer HEVC`, and `Daily` profiles unless explicitly avoided.
4. **Remux opt-in:** Exclude `Remux-1080p` and TV `Remux-2160p` by default on non-Collector presets.
5. **Two-mode same-stage upgrades:** Support `Upgrade for major improvements` vs. `Stop once target quality is met`.
6. **First-class Daily Shows:** Equal-rank 720p/1080p Fast HD grab-once lifecycle + optional `Default Daily Show Profile` on TV libraries and auto-switching in `Add Title`, Requests, and Import Lists.
7. **Comprehensive Anime (Series + Movies):** 4 Anime presets (adding `Dub / Dual-Audio Only` and blocking Dub-only on `Subbed Fast`), unified `+3000 / +1500` SeaDex bonuses, and automatic SeaDex + anime-safe rules for mapped **Anime Movies** in `Movies` libraries.
8. **50+ Household Languages + Foreign Policy:** Support any primary household language while welcoming original-language foreign releases and blocking unrelated 3rd-language dubs.
9. **Smart Codec, 4-Way HDR/SDR, Decoupled AV1, 4-Way Audio, Streaming Masters & Editions:** Bake TRaSH/Dictionarry best practices directly into plain-English selectors and non-churning tie-breakers, with 1:1 `Clone to Advanced` parity.
