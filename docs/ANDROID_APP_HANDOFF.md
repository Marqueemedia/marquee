# Marquee Native Android Companion — Engineering Handoff (Dec 2026 Stack)

Complete, up-to-date handoff for building the native **Marquee Android companion app** (Kotlin / Jetpack Compose / Material 3 Expressive), verified against official Android / JetBrains / Maven releases as of **December 2026** and grounded 1:1 in Marquee v2’s landed Wave M1 + M2 backend contract ([MOBILE_API_TECH_SPEC.md](./MOBILE_API_TECH_SPEC.md), [MOBILE_PUSH_RELAY_SPEC.md](./MOBILE_PUSH_RELAY_SPEC.md), [ui/openapi.json](../ui/openapi.json)).

---

## 1. Non-Negotiable Modern Toolchain & Dependency Baseline

### Platform & Build Toolchain
- **JDK:** 21 LTS (minimum 17)
- **Gradle Wrapper:** `9.6.0` (minimum & default for AGP `9.5.x`)
- **Android Gradle Plugin (AGP):** **`9.5.3`** (built-in Kotlin enabled by default — **do NOT apply `org.jetbrains.kotlin.android`**; strict public DSL interfaces only)
- **Kotlin:** **`2.5.0`** (pin KGP `2.5.0` via root `buildscript` / `plugins` so built-in Kotlin compiles on 2.5.0; Compose Compiler & Serialization plugins match `2.5.0`)
- **KSP2:** **`2.3.16`** (standalone decoupled KSP2 versioning — **zero `kapt`**)
- **SDK Targets:**
  - `compileSdk`: **API `37.1`** (`compileSdk { version = release(37) { minorApiLevel = 1 } }` — required by Compose `1.13` / Material 3 `1.5.0`)
  - `targetSdk`: **`37`** (Android 17)
  - `minSdk`: **`26`** (Android 8.0+ — native `java.time`, `NotificationChannel`, hardware Keystore, modern TLS; exceeds WorkManager 2.12’s `minSdk 24` floor)

### `gradle/wrapper/gradle-wrapper.properties`
```properties
distributionBase=GRADLE_USER_HOME
distributionPath=wrapper/dists
distributionUrl=https\://services.gradle.org/distributions/gradle-9.6.0-bin.zip
zipStoreBase=GRADLE_USER_HOME
zipStorePath=wrapper/dists
```

### `gradle/libs.versions.toml` (100% Current Stable — Zero Legacy Packages)
```toml
[versions]
agp = "9.5.3"
kotlin = "2.5.0"
ksp = "2.3.16"
googleServices = "4.6.0"

# Jetpack Compose & Material 3 Expressive (Stable)
composeBom = "2026.12.00" # Maps Compose UI/Foundation 1.13.1 & Material 3 1.5.0 (Expressive Stable)
material3Adaptive = "1.3.0"
nav3 = "1.2.2"

# AndroidX Core & Platform
coreKtx = "1.20.0" # Includes NotificationCompat.ProgressStyle (Live Updates)
coreSplashscreen = "1.2.0"
activityCompose = "1.13.1"
lifecycle = "2.11.1"
browser = "1.10.0"
biometric = "1.4.0"
glance = "1.2.0"

# DI (Hilt + KSP2 — AGP 9 compatible)
hilt = "2.61.4"
androidxHilt = "1.4.0"

# Storage & Security (DataStore + Tink — replaces deprecated security-crypto)
datastore = "1.3.0"
tink = "1.24.0"
room = "2.8.5"
paging = "3.5.3"
work = "2.12.0"

# Networking, Serialization & Images
ktor = "3.6.3"
okhttp = "5.5.1"
kotlinxSerialization = "1.13.0"
kotlinxCoroutines = "1.11.0"
kotlinxDatetime = "0.9.1"
coil = "3.7.0"

# Push & QR (FOSS-first)
unifiedPush = "3.3.6"
firebaseBom = "35.3.0"
camerax = "1.6.2"
zxingCore = "3.6.0"

# Testing
junit = "4.13.2"
turbine = "1.2.1"
mockk = "1.14.13"

[plugins]
android-application = { id = "com.android.application", version.ref = "agp" }
android-library = { id = "com.android.library", version.ref = "agp" }
# NOTE: Do NOT add org.jetbrains.kotlin.android — AGP 9 has built-in Kotlin!
kotlin-compose = { id = "org.jetbrains.kotlin.plugin.compose", version.ref = "kotlin" }
kotlin-serialization = { id = "org.jetbrains.kotlin.plugin.serialization", version.ref = "kotlin" }
ksp = { id = "com.google.devtools.ksp", version.ref = "ksp" }
hilt = { id = "com.google.dagger.hilt.android", version.ref = "hilt" }
room = { id = "androidx.room", version.ref = "room" }
google-services = { id = "com.google.gms.google-services", version.ref = "googleServices" }

[libraries]
# Compose BOM + Material 3 Expressive 1.5.0
androidx-compose-bom = { group = "androidx.compose", name = "compose-bom", version.ref = "composeBom" }
androidx-compose-ui = { group = "androidx.compose.ui", name = "ui" }
androidx-compose-ui-graphics = { group = "androidx.compose.ui", name = "ui-graphics" }
androidx-compose-ui-tooling = { group = "androidx.compose.ui", name = "ui-tooling" }
androidx-compose-ui-tooling-preview = { group = "androidx.compose.ui", name = "ui-tooling-preview" }
androidx-compose-foundation = { group = "androidx.compose.foundation", name = "foundation" }
androidx-compose-material3 = { group = "androidx.compose.material3", name = "material3" }
androidx-compose-material3-window-size = { group = "androidx.compose.material3", name = "material3-window-size-class" }
androidx-compose-material3-adaptive-navigation-suite = { group = "androidx.compose.material3", name = "material3-adaptive-navigation-suite" }
androidx-compose-material-icons-extended = { group = "androidx.compose.material", name = "material-icons-extended" }

# Material 3 Adaptive + Navigation 3 (Stable)
androidx-compose-adaptive = { group = "androidx.compose.material3.adaptive", name = "adaptive", version.ref = "material3Adaptive" }
androidx-compose-adaptive-layout = { group = "androidx.compose.material3.adaptive", name = "adaptive-layout", version.ref = "material3Adaptive" }
androidx-compose-adaptive-navigation3 = { group = "androidx.compose.material3.adaptive", name = "adaptive-navigation3", version.ref = "material3Adaptive" }
androidx-navigation3-runtime = { group = "androidx.navigation3", name = "navigation3-runtime", version.ref = "nav3" }
androidx-navigation3-ui = { group = "androidx.navigation3", name = "navigation3-ui", version.ref = "nav3" }
androidx-lifecycle-viewmodel-navigation3 = { group = "androidx.lifecycle", name = "lifecycle-viewmodel-navigation3", version.ref = "lifecycle" }

# Core, Activity, Lifecycle, Browser, Biometric, Glance
androidx-core-ktx = { group = "androidx.core", name = "core-ktx", version.ref = "coreKtx" }
androidx-core-splashscreen = { group = "androidx.core", name = "core-splashscreen", version.ref = "coreSplashscreen" }
androidx-activity-compose = { group = "androidx.activity", name = "activity-compose", version.ref = "activityCompose" }
androidx-lifecycle-runtime-compose = { group = "androidx.lifecycle", name = "lifecycle-runtime-compose", version.ref = "lifecycle" }
androidx-lifecycle-viewmodel-compose = { group = "androidx.lifecycle", name = "lifecycle-viewmodel-compose", version.ref = "lifecycle" }
androidx-browser = { group = "androidx.browser", name = "browser", version.ref = "browser" }
androidx-biometric = { group = "androidx.biometric", name = "biometric", version.ref = "biometric" }
androidx-biometric-compose = { group = "androidx.biometric", name = "biometric-compose", version.ref = "biometric" }
androidx-glance-appwidget = { group = "androidx.glance", name = "glance-appwidget", version.ref = "glance" }
androidx-glance-material3 = { group = "androidx.glance", name = "glance-material3", version.ref = "glance" }

# DI (Hilt 2.61.4 + AndroidX Hilt 1.4.0)
hilt-android = { group = "com.google.dagger", name = "hilt-android", version.ref = "hilt" }
hilt-compiler = { group = "com.google.dagger", name = "hilt-compiler", version.ref = "hilt" }
androidx-hilt-lifecycle-viewmodel-compose = { group = "androidx.hilt", name = "hilt-lifecycle-viewmodel-compose", version.ref = "androidxHilt" }
androidx-hilt-work = { group = "androidx.hilt", name = "hilt-work", version.ref = "androidxHilt" }
androidx-hilt-compiler = { group = "androidx.hilt", name = "hilt-compiler", version.ref = "androidxHilt" }

# DataStore + Official Tink AEAD + Room + Paging + WorkManager
androidx-datastore = { group = "androidx.datastore", name = "datastore", version.ref = "datastore" }
androidx-datastore-preferences = { group = "androidx.datastore", name = "datastore-preferences", version.ref = "datastore" }
androidx-datastore-tink = { group = "androidx.datastore", name = "datastore-tink", version.ref = "datastore" }
tink-android = { group = "com.google.crypto.tink", name = "tink-android", version.ref = "tink" }
androidx-room-runtime = { group = "androidx.room", name = "room-runtime", version.ref = "room" }
androidx-room-ktx = { group = "androidx.room", name = "room-ktx", version.ref = "room" }
androidx-room-paging = { group = "androidx.room", name = "room-paging", version.ref = "room" }
androidx-room-compiler = { group = "androidx.room", name = "room-compiler", version.ref = "room" }
androidx-paging-runtime = { group = "androidx.paging", name = "paging-runtime", version.ref = "paging" }
androidx-paging-compose = { group = "androidx.paging", name = "paging-compose", version.ref = "paging" }
androidx-work-runtime-ktx = { group = "androidx.work", name = "work-runtime-ktx", version.ref = "work" }

# Networking & Serialization
ktor-client-core = { group = "io.ktor", name = "ktor-client-core", version.ref = "ktor" }
ktor-client-okhttp = { group = "io.ktor", name = "ktor-client-okhttp", version.ref = "ktor" }
ktor-client-content-negotiation = { group = "io.ktor", name = "ktor-client-content-negotiation", version.ref = "ktor" }
ktor-serialization-kotlinx-json = { group = "io.ktor", name = "ktor-serialization-kotlinx-json", version.ref = "ktor" }
ktor-client-auth = { group = "io.ktor", name = "ktor-client-auth", version.ref = "ktor" }
ktor-client-sse = { group = "io.ktor", name = "ktor-client-sse", version.ref = "ktor" }
ktor-client-logging = { group = "io.ktor", name = "ktor-client-logging", version.ref = "ktor" }
okhttp = { group = "com.squareup.okhttp3", name = "okhttp", version.ref = "okhttp" }
kotlinx-serialization-json = { group = "org.jetbrains.kotlinx", name = "kotlinx-serialization-json", version.ref = "kotlinxSerialization" }
kotlinx-coroutines-android = { group = "org.jetbrains.kotlinx", name = "kotlinx-coroutines-android", version.ref = "kotlinxCoroutines" }
kotlinx-datetime = { group = "org.jetbrains.kotlinx", name = "kotlinx-datetime", version.ref = "kotlinxDatetime" }

# Images (Coil 3)
coil-compose = { group = "io.coil-kt.coil3", name = "coil-compose", version.ref = "coil" }
coil-network-okhttp = { group = "io.coil-kt.coil3", name = "coil-network-okhttp", version.ref = "coil" }

# Push & QR
unifiedpush-connector = { group = "org.unifiedpush.android", name = "connector", version.ref = "unifiedPush" }
firebase-bom = { group = "com.google.firebase", name = "firebase-bom", version.ref = "firebaseBom" }
firebase-messaging = { group = "com.google.firebase", name = "firebase-messaging" }
androidx-camera-core = { group = "androidx.camera", name = "camera-core", version.ref = "camerax" }
androidx-camera-camera2 = { group = "androidx.camera", name = "camera-camera2", version.ref = "camerax" }
androidx-camera-lifecycle = { group = "androidx.camera", name = "camera-lifecycle", version.ref = "camerax" }
androidx-camera-compose = { group = "androidx.camera", name = "camera-compose", version.ref = "camerax" }
zxing-core = { group = "com.google.zxing", name = "core", version.ref = "zxingCore" }

# Testing
junit = { group = "junit", name = "junit", version.ref = "junit" }
kotlinx-coroutines-test = { group = "org.jetbrains.kotlinx", name = "kotlinx-coroutines-test", version.ref = "kotlinxCoroutines" }
turbine = { group = "app.cash.turbine", name = "turbine", version.ref = "turbine" }
mockk = { group = "io.mockk", name = "mockk", version.ref = "mockk" }
ktor-client-mock = { group = "io.ktor", name = "ktor-client-mock", version.ref = "ktor" }
androidx-room-testing = { group = "androidx.room", name = "room-testing", version.ref = "room" }
androidx-work-testing = { group = "androidx.work", name = "work-testing", version.ref = "work" }
androidx-compose-ui-test-junit4 = { group = "androidx.compose.ui", name = "ui-test-junit4" }
androidx-compose-ui-test-manifest = { group = "androidx.compose.ui", name = "ui-test-manifest" }
```

### Root `build.gradle.kts` Note (AGP 9.5 + Kotlin 2.5.0)
AGP 9.5 bundles KGP 2.2.10 by default (AGP 9.6 raises default to 2.5.0). To compile on **Kotlin 2.5.0** with AGP `9.5.3` built-in Kotlin enabled, add `org.jetbrains.kotlin:kotlin-gradle-plugin:2.5.0` to root `buildscript { dependencies { ... } }` (alongside `plugins { ... apply false }`), and **never** apply `org.jetbrains.kotlin.android` in subprojects:
```kotlin
// Top-level build.gradle.kts
buildscript {
    dependencies {
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.5.0")
    }
}

plugins {
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.android.library) apply false
    alias(libs.plugins.kotlin.compose) apply false
    alias(libs.plugins.kotlin.serialization) apply false
    alias(libs.plugins.ksp) apply false
    alias(libs.plugins.hilt) apply false
    alias(libs.plugins.room) apply false
    alias(libs.plugins.google.services) apply false
}
```
And in `app/build.gradle.kts`:
```kotlin
android {
    compileSdk {
        version = release(37) {
            minorApiLevel = 1
        }
    }
    defaultConfig {
        minSdk = 26
        targetSdk = 37
    }
    flavorDimensions += "distribution"
    productFlavors {
        create("foss") {
            dimension = "distribution"
            applicationIdSuffix = ".foss"
            buildConfigField("boolean", "HAS_FCM", "false")
        }
        create("play") {
            dimension = "distribution"
            buildConfigField("boolean", "HAS_FCM", "true")
        }
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
}
// Apply google-services ONLY when building the `play` flavor so `foss` stays 100% GMS-free.
```

---

## 2. Hard "Never Use" Legacy Ban List

Reject any PR or generated snippet that introduces any of these obsolete APIs/packages:
- **Build/Toolchain:** AGP `< 9.5`, Gradle `< 9.6`, `org.jetbrains.kotlin.android`, `kapt` / `legacy-kapt`, `BaseExtension` / `applicationVariants`, `android.useAndroidX=true` (default in AGP 9), `android.enableJetifier=true`.
- **UI/Navigation:** `androidx.compose.material:material` (Material 2 — officially deprecated), `androidx.navigation:navigation-compose` (Nav 2), `androidx.hilt:hilt-navigation-compose` (use `androidx.hilt:hilt-lifecycle-viewmodel-compose:1.4.0`), `com.google.accompanist:*` (deprecated), `currentWindowAdaptiveInfo()` v1 (use V2), stateless `Slider` overloads (use `SliderState`), `TopAppBarScrollBehavior.isAtTop` (renamed to `isAtStart`), `EdgeToEdge.enable()` (use `WindowCompat.enableEdgeToEdge(window)`), XML Views / Fragments / `RecyclerView`.
- **Storage/Security:** `androidx.security:security-crypto` / `EncryptedSharedPreferences` / `EncryptedFile` (deprecated — use `androidx.datastore:datastore-tink:1.3.0` + `AeadSerializer` + `DataStore.Builder`), `DataStoreFactory` (use `DataStore.Builder`), blanket `TrustAllCerts` / `HostnameVerifier { _, _ -> true }` (use TOFU SHA-256 pinning).
- **Networking/Media/Scanning:** `Gson` / `Moshi` / `Retrofit` + reflection proxies, `Glide` / `Picasso` / Coil 2 (`io.coil-kt:coil-compose`), `mlkit-barcode-scanning` in `foss` flavor (use CameraX `camera-compose` + `zxing-core:3.6.0` in shared code so both flavors work offline with zero GMS!).

---

## 3. Architecture & Multi-Module Layout

Keep clean, unidirectional-data-flow (UDF) modules so build times stay fast and `foss` vs `play` isolation is enforced at compile time:

```text
marquee-android/
├── app/                          # MainActivity, Nav3 NavDisplay shell, Play/FOSS push bindings, Glance widgets
├── build-logic/                  # Convention plugins (AGP 9 public DSL, Compose, Hilt+KSP2, Room)
├── core/
│   ├── model/                    # Pure Kotlin domain models, permissions, RBAC helpers, deep-link URI parser
│   ├── network/                  # Ktor 3 + OkHttp 5 engine, TOFU SHA-256 TLS, local/remote failover, mqd_/mqr_ single-flight auth, SSE client
│   ├── crypto/                   # Pure-JDK RFC 8291 (aes128gcm) E2E push decryptor + P-256 keygen + Appendix A unit tests
│   ├── datastore/                # DataStore 1.3 + datastore-tink AeadSerializer (tokens, E2E private key, TOFU cert pins, servers)
│   ├── database/                 # Room 2.8.5 instance_id-scoped offline cache (home, inbox, catalog summaries)
│   ├── push/                     # PushTransportCoordinator (UnifiedPush 3.3.6, FCM plug-in, WorkManager direct_poll, Android 16/17 Live Updates)
│   └── designsystem/             # MaterialExpressiveTheme (M3 1.5.0), MotionScheme.expressive(), shared expressive components, Coil 3 artwork loader
└── feature/
    ├── onboarding/               # Server URL + TOFU cert confirmation, QR scanner (CameraX+ZXing), Device Code, Local/Jellyfin, OIDC/Plex Custom Tabs
    ├── home/                     # /mobile/home composite dashboard (In-Flight Time-to-Couch, Leaving Soon, Calendar, Admin Summary)
    ├── discover/                 # Discover shelves, search, /mobile/resolve-url Share Sheet landing, Request flow
    ├── library/                  # Paging 3 library browse, Media Detail, Targets, Episodes, Subtitles, Issues
    ├── requests/                 # Requests & Media Issues list + Staff approve/decline/replace moderation
    ├── activity/                 # Live Queue (SSE), History, Blocklist, Wanted, Jobs (permission-gated)
    ├── inbox/                    # Server-backed notification bell (/mobile/inbox) + mark-read
    └── settings/                 # Multi-server switcher, Push transport & Quiet Hours (/mobile/preferences), Devices (/mobile/devices), Biometric lock
```

---

## 4. Material 3 Expressive (`1.5.0` Stable) & Navigation 3 (`1.2.2` Stable)

### 4.1 Expressive Theme Setup
Wrap the app root in **`MaterialExpressiveTheme`** with **`MotionScheme.expressive()`** and dynamic color (Android 12+ `dynamicDarkColorScheme`/`dynamicLightColorScheme` with a curated Marquee cinema-slate/amber fallback palette matching Marquee Web’s themes):

```kotlin
@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun MarqueeTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    dynamicColor: Boolean = true,
    content: @Composable () -> Unit,
) {
    val context = LocalContext.current
    val colorScheme = when {
        dynamicColor && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ->
            if (darkTheme) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        darkTheme -> MarqueeDarkColorScheme
        else -> MarqueeLightColorScheme
    }

    MaterialExpressiveTheme(
        colorScheme = colorScheme,
        motionScheme = MotionScheme.expressive(),
        typography = MarqueeExpressiveTypography,
        shapes = MarqueeExpressiveShapes,
        content = content,
    )
}
```

### 4.2 Signature Material 3 Expressive Components → Marquee Screens
| M3 Expressive (`1.5.0`) Component | Where to Use in Marquee Android |
| :--- | :--- |
| **`HorizontalMultiBrowseCarousel` / `HorizontalCenteredHeroCarousel`** | Discover shelves, Leaving Soon shelf, Trending & Personal Taste carousels |
| **`LinearWavyProgressIndicator` / `CircularWavyProgressIndicator`** | Active download / Time-to-Couch progress bars, background job progress |
| **`LoadingIndicator` / `ContainedLoadingIndicator`** | Shape-morphing pull-to-refresh & async detail/search loading states |
| **`HorizontalFloatingToolbar`** | Contextual actions on Media Detail (Request / Watchlist / Search / Report Issue) & Queue items |
| **`FloatingActionButtonMenu`** | Home/Library quick-add FAB expanding to Search, Scan QR, Paste Link |
| **`SplitButton` & `ButtonGroup`** | Request primary action + Quality Profile dropdown; Staff Approve / Decline pairs |
| **`LargeFlexibleTopAppBar`** | Scroll-reactive headers (`isAtStart`, `ScrollableState`) across Home, Library, Discover, Settings |
| **`SingleSelectionSegmentedListItem` / `SegmentedListItemWithExpansion`** | Notification preferences, Server switcher, Push devices, Version Targets & Seasons |
| **`NavigationSuiteScaffold` + `ListDetailSceneStrategy`** | Auto-switches Bottom Bar (phone) ↔ Navigation Rail (tablet/foldable) + 2-pane List/Detail via `adaptive-navigation3:1.3.0` |

### 4.3 Navigation 3 + Hilt `1.4.0` Pattern
Use `NavDisplay` with **both** `rememberSaveableStateHolderNavEntryDecorator()` and `rememberViewModelStoreNavEntryDecorator()`, and pass `@Serializable` `NavKey` arguments via Hilt `@AssistedInject` (`androidx.hilt.lifecycle.viewmodel.compose.hiltViewModel`):
```kotlin
@Serializable sealed interface MarqueeKey : NavKey {
    @Serializable data object Home : MarqueeKey
    @Serializable data class MediaDetail(val mediaItemId: Long) : MarqueeKey
    @Serializable data class RequestDetail(val requestId: Long) : MarqueeKey
    @Serializable data class IssueDetail(val issueId: Long) : MarqueeKey
    @Serializable data object Queue : MarqueeKey
    @Serializable data object Inbox : MarqueeKey
    @Serializable data object QrScanner : MarqueeKey
}

NavDisplay(
    backStack = backStack,
    onBack = { backStack.removeLastOrNull() },
    sceneStrategies = listOf(rememberListDetailSceneStrategy()),
    entryDecorators = listOf(
        rememberSaveableStateHolderNavEntryDecorator(),
        rememberViewModelStoreNavEntryDecorator(),
    ),
    entryProvider = entryProvider {
        entry<MarqueeKey.MediaDetail>(metadata = ListDetailSceneStrategy.detailPane()) { key ->
            val vm = hiltViewModel<MediaDetailViewModel, MediaDetailViewModel.Factory>(
                creationCallback = { factory -> factory.create(key) },
            )
            MediaDetailScreen(vm)
        }
    },
)
```
Use Navigation 3’s built-in **`ResultEventBus` / `ResultEffect`** for modal returns (e.g., QR scan → onboarding) and **`androidx.navigation3.runtime.deeplink`** (`DeepLinkRequest` / `DeepLinkMatcher`) for `marquee://*` deep links.

### 4.4 Android 16/17 Live Updates (Native Time-to-Couch Progress)
On Android 16+ (API 36+, `androidx.core:core-ktx:1.20.0`), promote active download/import progress onto the lock screen & status-bar chip via **`NotificationCompat.ProgressStyle`** (Android’s native counterpart to iOS Live Activities):
- Declare `<uses-permission android:name="android.permission.POST_PROMOTED_NOTIFICATIONS" />` in `AndroidManifest.xml`.
- Gate via `NotificationManagerCompat.from(context).canPostPromotedNotifications()` (offer a button to `Settings.ACTION_APP_NOTIFICATION_PROMOTION_SETTINGS` if disabled).
- Build ongoing notifications with `.setRequestPromotedOngoing(true)`, `.setOngoing(true)`, `.setShortCriticalText("68%")`, `.setColorized(false)` (required for promotion!), no `RemoteViews`, and `NotificationCompat.ProgressStyle()` with 3 stage segments (`Queued` → `Downloading` → `Importing`), updated live from SSE `request.progress` events and dismissed cleanly on `download.imported` / `download.failed`.

---

## 5. Secure Storage Pattern (`DataStore 1.3.0` + `datastore-tink` — Zero Deprecated APIs)

Store all `mqd_` access tokens, `mqr_` refresh tokens, RFC 8291 P-256 private key bytes, `e2e_auth_secret`, custom proxy headers, and TOFU certificate pins in an encrypted `DataStore<SecretVault>` using the official `androidx.datastore:datastore-tink:1.3.0` `AeadSerializer` + `DataStore.Builder`:

```kotlin
AeadConfig.register()
val keysetHandle = AndroidKeysetManager.Builder()
    .withSharedPref(context, "marquee_vault_keyset", "marquee_vault_keyset_prefs")
    .withKeyTemplate(KeyTemplate.createFrom(PredefinedAeadParameters.AES256_GCM))
    .withMasterKeyUri("android-keystore://marquee_master_key")
    .build()
    .keysetHandle

val aead = keysetHandle.getPrimitive(RegistryConfiguration.get(), Aead::class.java)
val serializer = AeadSerializer(
    aead = aead,
    wrappedSerializer = SecretVaultJsonSerializer, // kotlinx.serialization ByteArray serializer
    associatedData = "marquee_secret_vault_v1.enc".encodeToByteArray(), // prevents ciphertext swap
)

val vaultStore = DataStore.Builder(
    storage = FileStorage(serializer) { File(context.noBackupFilesDir, "marquee_secret_vault_v1.enc") },
    context = appCoroutineContext, // application-scoped SupervisorJob + Dispatchers.IO
)
    .setCorruptionHandler(ReplaceFileCorruptionHandler { SecretVault.EMPTY })
    .build()
```
Keep `android:allowBackup="false"` (or exclude `noBackupFilesDir` / Tink keyset prefs in `data_extraction_rules.xml`) so encrypted tokens never break across device restores.

---

## 6. Exact Marquee v2 Backend Integration Contract

Export the complete OpenAPI 3.1 contract from [ui/openapi.json](../ui/openapi.json) as the source of truth for DTO generation/verification.

### 6.1 Homelab Networking & Multi-Server Profiles
Each saved server profile stores:
- `instanceId: String` (UUIDv4 from `GET /api/v1/mobile/handshake` — **cache key for Room & Coil**)
- `localUrl: String?` (LAN / Tailscale URL, optional Wi-Fi SSID trigger) + `remoteUrl: String` — both supporting arbitrary **`PUBLIC_URL` subpaths** (e.g., `https://home.example.com/marquee` → all API calls target `{baseUrl}/api/v1/...`; never assume root `/`).
- `customHeaders: Map<String, String>` (for reverse-proxy edge bypass headers like Cloudflare Access Service Tokens).
- `pinnedCertSha256: String?` (**TOFU SHA-256 certificate pinning**): when OkHttp encounters an untrusted self-signed cert, present the certificate’s CN/SAN/expiry/SHA-256 fingerprint to the user for explicit approval, store the pin in `SecretVault`, and enforce it strictly in a custom `X509TrustManager`.
- **Failover:** Probe `localUrl` first with a short connect timeout (`1.5s`) when on matching Wi-Fi/VPN; fall back transparently to `remoteUrl`.
- **Artwork Auth:** Share the authenticated/TOFU-pinned `OkHttpClient` with Coil 3 (`coil-network-okhttp`) so relative paths like `/api/v1/artwork/media/412/poster?size=250&v=...` resolve against `{baseUrl}` with `Authorization: Bearer mqd_...`.

### 6.2 Authentication & Onboarding (`routes/auth/device.rs`)
- **Tokens:**
  - Access token: `mqd_...` (7-day TTL) sent in `Authorization: Bearer mqd_...`.
  - Refresh token: `mqr_...` (90-day sliding TTL, single-use rotation).
  - **No `Origin` / `Referer` headers** on native HTTP calls so Marquee’s CSRF guard exempts `mqd_` Bearer requests automatically.
  - **Never** send `mqd_` in `X-Api-Key` or cookies; **never** send `mqr_` in `Authorization: Bearer`.
- **Single-Flight Refresh (`POST /api/v1/auth/device/refresh`):**
  - Body: `{ "refresh_token": "mqr_...", "app_version": "1.0.0" }`.
  - Serialize refresh inside a Kotlin `Mutex` (or Ktor `Auth` `bearer { refreshTokens { ... } }`) so parallel 401s never race two rotations (replaying an older `mqr_` triggers server-side **replay detection** and revokes the entire session!).
  - Persist new `mqd_` + `mqr_` atomically to `SecretVault` **before** releasing the mutex. If refresh returns `401`, clear tokens for that server and navigate to re-pair.
- **All 4 Supported Onboarding Flows:**
  1. **Handshake first (unauthenticated):** `GET /api/v1/mobile/handshake` → verify `api_version == 1`, `initialized == true`, check `min_android_version` (currently `"0.1.0"`), inspect `auth_providers` (`local_enabled`, `oidc_enabled`, `oidc_display_name`, `plex_enabled`, `jellyfin_enabled`, `forward_auth_enabled`) and `push` (`inbox_enabled`, `unified_push_enabled`, `relay_enabled`, `relay_configured`).
  2. **QR Quick Connect (Primary — works behind Forward-Auth/OIDC/Plex/Jellyfin/Local):**
     - Scan QR payload `marquee-pair://v1?url=<encoded_base_url>&code=<XXXX-XXXX>&instance_id=<uuid>` with CameraX `camera-compose` + `zxing-core`.
     - Call `POST /api/v1/auth/device/claim` with `{ code, platform: "android", device_name, device_model, app_version }`.
  3. **Device Code (No-Camera Flow):**
     - `POST /api/v1/auth/device/code` → show `user_code` (`XXX-XXX`) → poll `POST /api/v1/auth/device/poll` with `{ device_code_secret }` every `poll_interval_secs` (`5s`) until `status == "approved"` (returns tokens once) or `"denied"` / `"expired"`.
  4. **Direct & System-Browser Flows:**
     - Local: `POST /api/v1/auth/device/login` (`{ username, password, platform: "android", device_name, device_model, app_version }`).
     - Jellyfin/Silo: `POST /api/v1/auth/device/jellyfin/login`.
     - OIDC (Custom Tabs `androidx.browser:1.10.0`): `POST /api/v1/auth/device/oidc/start` → open `authorize_url` in Custom Tab → catch redirect `marquee://auth/oidc/callback?code=...&state=...` (admins must also register `marquee://auth/oidc/callback` as an additional Redirect URI in their IdP) → `POST /api/v1/auth/device/oidc/callback` with `{ code, state, handshake_nonce, platform: "android", device_name, device_model, app_version }`.
     - Plex (Custom Tabs): `POST /api/v1/auth/device/plex/start` → open `auth_url` → poll `POST /api/v1/auth/device/plex/poll` with `{ pin_id, poll_nonce, ... }`.
- **Sign Out:** `POST /api/v1/auth/device/logout` (cascades linked `user_push_devices` server-side!), then wipe server entry from `SecretVault` + Room.

### 6.3 Mobile API Endpoints ([mod.rs](../crates/marquee-server/src/routes/mobile/mod.rs), [push.rs](../crates/marquee-server/src/routes/mobile/push.rs))
| Method & Path | Purpose | Key Contract Details |
| :--- | :--- | :--- |
| `GET /api/v1/mobile/handshake` | Server identity & capability discovery | Public; returns `instance_id`, `instance_name`, `server_version`, `api_version`, `min_android_version`, `public_url`, `mounted_base_path`, `auth_providers`, `push`, `activity_monitor_enabled` |
| `GET /api/v1/activity/status` | Check connected Tracearr/Tautulli monitors | Requires `queue.view`; drives showing/hiding the Streaming tab |
| `GET /api/v1/activity/summary` | Cached active stream counts & bandwidth | Requires `queue.view`; 10s TTL; `recent_violations_count` gated on `queue.manage` |
| `GET /api/v1/activity/streams` | Aggregated live streams & bandwidth | Requires `queue.view`; includes `media_server_type`, `position_secs`, `duration_secs`, `media_item_id`, `tmdb_id`, and safe Marquee-relative `poster_url`/`user_avatar_url`; `ip_address` included only with `queue.manage`/`system.audit` |
| `POST /api/v1/activity/streams/terminate` | Stop an active stream | Requires `queue.manage`; body `{ monitor_id, stream_id, reason? }`; audited in `audit_logs`; emits `activity.updated` |
| `GET /api/v1/activity/history` | Watch history (`?page=&page_size=&mine=`) | Requires `queue.view`; `mine=true` also allowed for `library.view`/`requests.create` (strictly scoped to caller's local + linked federated usernames); includes `monitor_type`, `has_more`, `media_item_id`, `tmdb_id`, `poster_url`, `user_avatar_url` |
| `GET /api/v1/activity/{stats,users}` | Playback trends/top media, users | Requires `queue.view`; moderation fields (`recent_violations`, `trust_score`, `total_violations`) gated on `queue.manage` |
| `GET /api/v1/activity/violations` | Tracearr rule/abuse violations | Requires `queue.manage`; returns `supported: false` for Tautulli |
| `GET /api/v1/activity/monitors/{id}/artwork?path=...` | Proxied raster stream artwork | Requires `queue.view` or `library.view`; fetch with `Authorization: Bearer mqd_...` |
| `GET /api/v1/mobile/home` | Composite cellular-friendly dashboard | Returns `in_flight_requests`, `leaving_soon`, `upcoming_calendar`, `unread_notifications_count`, `admin_summary` (`null` if non-staff; includes cached `active_streams_count`/`active_transcode_count` for `queue.view`) |
| `GET /api/v1/mobile/resolve-url?url=...` | OS Share Sheet target lookup | Requires `library.view`; supports IMDb, TMDB, TVDB, AniList, MAL, Trakt, Letterboxd, `marquee://*` |
| `GET /api/v1/mobile/inbox` | Notification Bell & `direct_poll` catch-up | Query: `since` (RFC 3339), `unread_only` (`bool`), `before_id` (`Long`), `limit` (`1..=100`, default `50`) → `{ items, unread_count, has_more }` |
| `POST /api/v1/mobile/inbox/read` | Mark notifications read | Body: `{ "all": true }` **OR** `{ "ids": [1, 2] }` (never both; empty `ids` → `400`; missing/foreign ID → `404`) |
| `GET /api/v1/mobile/devices` | List caller’s push devices | Returns `PushDeviceDto[]` (`is_current_session`, `platform`, `transport`, `push_provider`, `has_e2e_key`, `last_error`, `last_delivered_at`) |
| `POST /api/v1/mobile/devices` | Register Android push device | `201 Created`; cap `10`/user; `platform: "android"`, `transport: "direct_poll" \| "unified_push" \| "relay"` (`push_provider`: `"none"` / `"unified_push"` / `"fcm"`) |
| `PATCH /api/v1/mobile/devices/{id}` | Rotate FCM/UnifiedPush token or `app_version` | Preserves omitted secrets; returns `409 Conflict` on concurrent update (retry cleanly!) |
| `DELETE /api/v1/mobile/devices/{id}` | Unregister push device | `204 No Content` |
| `POST /api/v1/mobile/devices/{id}/test` | Enqueue E2E test push | `202 Accepted`; `15s` per-device cooldown (`429`) |
| `GET / PUT /api/v1/mobile/preferences` | Master toggle, 11 category toggles (incl. `activity_violation`), DST quiet hours | `quiet_hours_start_min` & `quiet_hours_end_min` (`0..=1439`, must differ), `quiet_hours_tz` (IANA string e.g. `TimeZone.getDefault().id`) |

> **RBAC UI Adaptation:** Read `principal.permissions` from auth response / `GET /api/v1/auth/me` and hide tabs/actions the user lacks (`library.view`, `requests.create`, `requests.manage`, `queue.view`, `queue.manage`, `calendar.view`, `system.settings`). Never hardcode role names.

### 6.4 Real-Time SSE Resume (`GET /api/v1/events`)
Use Ktor’s **`ktor-client-sse`** while app is foregrounded (cancel on `ON_STOP` after ~15s grace):
- Store the latest wire `id` (`<boot_id>:<seq>`) in memory/DataStore and send `Last-Event-ID: <boot_id>:<seq>` on reconnect.
- If server emits **`event: system.resync`** (restart or `> 512` event gap), perform a single clean refresh of active screens and adopt the new `id` (prevents resync loops).
- **All 16 Exact Wire Event Names** ([events.rs](../crates/marquee-core/src/events.rs)):
  `job.started`, `job.progress`, `job.completed`, `job.failed`, `media.updated`, `queue.updated`, `download.imported`, `download.failed`, `health.updated`, `request.created`, `request.updated`, `request.progress`, `issue.updated`, `watchlist.updated`, `import_list.synced`, `activity.updated` (summary-only transition event, gated on `queue.view`).

### 6.5 Multi-Transport Push & Pure-JDK RFC 8291 (`aes128gcm`) Decryption
- **Transport selection:**
  - `foss` flavor: UnifiedPush (`org.unifiedpush.android:connector:3.3.6`) if user has a distributor installed (`ntfy`, `Sunup`, `NextPush`, `Gotify`), else `direct_poll` (`WorkManager` periodic sync `GET /api/v1/mobile/inbox?since=...`).
  - `play` flavor: Choice of **Relay (FCM)** (if `handshake.push.relay_enabled == true`), **UnifiedPush**, or **Direct Poll**.
- **Key Generation (once per server profile, persisted in `SecretVault`):**
  - Generate EC P-256 keypair (`KeyPairGenerator.getInstance("EC")` with `ECGenParameterSpec("secp256r1")`) + 16 random bytes for `auth_secret`.
  - Encode public key as 65-byte uncompressed SEC1 (`0x04 || X(32) || Y(32)`) in **base64url without padding** → `e2e_p256dh_b64`.
  - Encode 16-byte auth secret in **base64url without padding** → `e2e_auth_secret`.
- **Decryption Wire Format** (exact mirror of [crypto.rs](../crates/marquee-integrations/src/mobile_push/crypto.rs)):
  - **UnifiedPush:** Raw HTTP body bytes are RFC 8291 `aes128gcm` ciphertext (`<= 3072` bytes).
  - **FCM (Relay):** Data-only FCM message with `data["encoding"] == "aes128gcm"` and `data["payload_b64"]` (base64url no padding → decode to bytes).
  - **Header (`86` bytes):** `salt[0..16]` | `rs[16..20]` (`4096` BE) | `idlen[20]` (`65`) | `as_public[21..86]` (65-byte uncompressed P-256 point `0x04 || X || Y`) | `ciphertext_and_tag[86..]`.
  - **Crypto steps (pure `java.security` + `javax.crypto`, zero extra crypto deps):**
    1. `ecdh_secret` (32B) = `ECDH(ua_private, as_public)`.
    2. `ikm_info` (144B) = `"WebPush: info\u0000".toByteArray(ASCII) + ua_public(65) + as_public(65)`.
    3. `ikm` (32B) = `HKDF-SHA256(salt = auth_secret, ikm = ecdh_secret, info = ikm_info, L = 32)`.
    4. `cek` (16B) = `HKDF-SHA256(salt = salt, ikm = ikm, info = "Content-Encoding: aes128gcm\u0000", L = 16)`.
    5. `nonce` (12B) = `HKDF-SHA256(salt = salt, ikm = ikm, info = "Content-Encoding: nonce\u0000", L = 12)`.
    6. Decrypt `ciphertext_and_tag` with `AES/GCM/NoPadding` (`GCMParameterSpec(128, nonce)`), strip trailing `0x00` padding and the final `0x02` delimiter byte → UTF-8 JSON envelope (`id` and entity IDs are JSON integers `int64`, matching OpenAPI `MobileNotificationDto.id`; `stage`/`progress_pct`/`eta_secs` are optional for Android 16/17 Live Updates):
       ```json
       {
         "v": 1, "id": 9042, "category": "request_pending",
         "title": "...", "body": "...", "deep_link": "marquee://request/42",
         "media_item_id": 412, "request_id": 42, "version_target_id": 81,
         "artwork_path": "/api/v1/artwork/media/412/poster?size=250&v=...",
         "actions": ["approve", "decline"],
         "stage": "downloading", "progress_pct": 68, "eta_secs": 140
       }
       ```
       Canonical `category` values (snake_case, matching `user_push_preferences`): `request_pending`, `request_approved`, `request_declined`, `request_available`, `issue_created`, `issue_resolved`, `download_failed`, `health_issue`, `leaving_soon`, `matchmaker_invite`, and `test`.
  - **Mandatory Unit Test:** Verify `Rfc8291Decryptor` against the **RFC 8291 Appendix A** vector (same vector used in [crypto.rs](../crates/marquee-integrations/src/mobile_push/crypto.rs))!
  - **Rich Notifications:** Fetch `artwork_path` via Coil/OkHttp with `mqd_` Bearer token for `LargeIcon` / `BigPictureStyle`, attach interactive notification actions (e.g., Approve/Decline request via `BroadcastReceiver` + `goAsync()`), and route tap to `deep_link`.

### 6.6 Deep Links, Package IDs & OS Share Sheet
- **Android `applicationId`s:** FOSS APK = `com.marquee.app.foss` | Play APK = `com.marquee.app`.
Register `intent-filter`s on `MainActivity` (`launchMode="singleTop"`):
- Custom scheme `marquee://`:
  - `marquee://media/{media_item_id}` → `MarqueeKey.MediaDetail`
  - `marquee://request/{request_id}` → `MarqueeKey.RequestDetail`
  - `marquee://issue/{issue_id}` → `MarqueeKey.IssueDetail`
  - `marquee://queue` → `MarqueeKey.Queue`
  - `marquee://leaving-soon` → `MarqueeKey.Home` (scroll/open Leaving Soon)
  - `marquee://calendar` → `MarqueeKey.Calendar`
  - `marquee://matchmaker/{room_code}` → future Matchmaker room
  - `marquee://auth/oidc/callback` → complete OIDC device flow
  - `marquee-pair://v1` → launch QR claim onboarding
- Share Sheet (`android.intent.action.SEND`, `text/plain`): extract shared URL → call `GET /api/v1/mobile/resolve-url?url=...` → jump straight to Media Detail (if `in_library`) or Request Sheet (if matched).

---

## 7. Phased Android Delivery Plan

1. **Milestone A1 — Foundation, Onboarding & Home:**
   - Gradle 9.6 + AGP `9.5.3` + Kotlin `2.5.0` + `foss`/`play` flavors + `MaterialExpressiveTheme` + Nav 3 shell + `DataStore-Tink` vault + Ktor 3/OkHttp 5 with TOFU cert pinning + `mqd_`/`mqr_` single-flight refresh.
   - All 4 onboarding flows (QR CameraX+ZXing, Device Code, Local/Jellyfin, OIDC/Plex Custom Tabs) + Home (`/mobile/home`) + SSE `Last-Event-ID` live updates.
2. **Milestone A2 — Library, Discover, Requests, Issues & Share Sheet:**
   - Paging 3 Library + Media Detail + Targets/Episodes/Subtitles + Discover carousels + Request submission & Staff Approve/Decline + Media Issues reporting/remediation + OS Share Sheet (`/mobile/resolve-url`).
3. **Milestone A3 — E2E Push, Notification Bell, Live Updates & Queue:**
   - Pure-JDK RFC 8291 decryptor (verified on Appendix A vector), UnifiedPush `3.3.6` (`foss` + `play`), FCM (`play` only), `WorkManager` `direct_poll`, Notification Bell (`/mobile/inbox`), Notification Preferences & Quiet Hours (`/mobile/preferences`), Live Queue + Android 16/17 **`NotificationCompat.ProgressStyle`** Live Updates.
4. **Milestone A4 — Polish, Widgets, Biometrics & Release Pipeline:**
   - Glance `1.2.0` Material 3 home widgets, `biometric-compose:1.4.0` app lock, Adaptive tablet/foldable 2-pane testing, R8 analyzer (`./gradlew :app:analyzeReleaseR8Config`), signed `foss` APK (GitHub Releases / Obtainium / F-Droid reproducible build) + `play` AAB.

---

### Authoritative References Used
- `documents/developer.android.com/build/releases/agp-9-0-0-release-notes`, `agp-9-5-0-release-notes`, `agp-9-6-0-release-notes`
- `documents/developer.android.com/develop/ui/compose/bom` & `bom-mapping` (`2026.12.00` → Compose `1.13.1`, Material 3 `1.5.0`)
- `documents/developer.android.com/blog/posts/jetpack-compose-november-2026-release` & `jetpack/androidx/releases/compose-material3`
- `documents/developer.android.com/guide/navigation/navigation-3/get-started` & `recipes/passingarguments` (`navigation3:1.2.2` + `hiltViewModel`)
- `documents/developer.android.com/jetpack/androidx/releases/compose-material3-adaptive` (`1.3.0` + `adaptive-navigation3`)
- `documents/developer.android.com/jetpack/androidx/releases/datastore` & `reference/kotlin/androidx/datastore/tink/AeadSerializer` (`1.3.0`)
- `documents/developer.android.com/develop/ui/compose/notifications/live-update` & `NotificationCompat.ProgressStyle`
- `documents/developer.android.com/about/versions/17/setup-sdk` (Android 17 / API 37)
