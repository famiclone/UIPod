//! Shared `En` / `Uk` localization catalog for UIPod (`WASM` + `Linux` + `Android`).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Lang {
    #[default]
    En,
    Uk,
}

impl Lang {
    #[inline]
    pub const fn from_is_uk(uk: bool) -> Self {
        if uk {
            Self::Uk
        } else {
            Self::En
        }
    }

    #[inline]
    pub const fn is_uk(self) -> bool {
        matches!(self, Self::Uk)
    }

    #[inline]
    pub const fn tr<'a>(self, en: &'a str, uk: &'a str) -> &'a str {
        match self {
            Self::En => en,
            Self::Uk => uk,
        }
    }

    pub fn from_rockbox_lang_file(raw: &str) -> Self {
        let s = raw.trim().trim_end_matches(".lng");
        let leaf = s.rsplit('/').next().unwrap_or(s);
        if leaf.eq_ignore_ascii_case("ukrainian") || leaf.eq_ignore_ascii_case("uk") {
            Self::Uk
        } else {
            Self::En
        }
    }

    pub const fn to_rockbox_lang_file(self) -> &'static str {
        match self {
            Self::En => "",
            Self::Uk => "ukrainian",
        }
    }
}

/// Exact 12 toggleable Main Menu rows from `apps/uipod_mainmenu.c`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MainMenuId {
    Browse = 0,
    Extras = 1,
    Artists = 2,
    Albums = 3,
    Genres = 4,
    Videos = 5,
    Songs = 6,
    Playlists = 7,
    Podcasts = 8,
    Audiobooks = 9,
    Television = 10,
    Shuffle = 11,
}

pub const ALL_MAIN_TOGGLES: [MainMenuId; 12] = [
    MainMenuId::Browse,
    MainMenuId::Extras,
    MainMenuId::Artists,
    MainMenuId::Albums,
    MainMenuId::Genres,
    MainMenuId::Videos,
    MainMenuId::Songs,
    MainMenuId::Playlists,
    MainMenuId::Podcasts,
    MainMenuId::Audiobooks,
    MainMenuId::Television,
    MainMenuId::Shuffle,
];

pub const TRANSITION_NAMES_EN: &[&str] = &["Off", "Slide", "Cover", "Fade", "Pixels", "Blinds"];
pub const TRANSITION_NAMES_UK: &[&str] = &[
    "Вимк.",
    "Зсув",
    "Каскад",
    "Затухання",
    "Пікселі",
    "Жалюзі",
];

pub const REPEAT_MODES_EN: &[&str] = &["Off", "All", "One"];
pub const REPEAT_MODES_UK: &[&str] = &["Вимк.", "Всі", "Один"];

pub const AUDIO_QUALITY_EN: &[&str] = &["Original", "320 kbps", "192 kbps", "128 kbps"];
pub const AUDIO_QUALITY_UK: &[&str] = &["Оригінал", "320 кбіт/с", "192 кбіт/с", "128 кбіт/с"];

pub const VIDEO_QUALITY_EN: &[&str] = &["Original", "720p", "480p"];
pub const VIDEO_QUALITY_UK: &[&str] = &["Оригінал", "720p", "480p"];

#[inline]
pub const fn main_menu_label(lang: Lang, id: MainMenuId) -> &'static str {
    match id {
        MainMenuId::Browse => lang.tr("Browse", "Огляд"),
        MainMenuId::Extras => lang.tr("Extras", "Екстра"),
        MainMenuId::Artists => lang.tr("Artists", "Артисти"),
        MainMenuId::Albums => lang.tr("Albums", "Альбоми"),
        MainMenuId::Genres => lang.tr("Genres", "Жанри"),
        MainMenuId::Videos => lang.tr("Videos", "Відео"),
        MainMenuId::Songs => lang.tr("Songs", "Пісні"),
        MainMenuId::Playlists => lang.tr("Playlists", "Плейлисти"),
        MainMenuId::Podcasts => lang.tr("Podcasts", "Подкасти"),
        MainMenuId::Audiobooks => lang.tr("Audiobooks", "Аудіокниги"),
        MainMenuId::Television => lang.tr("Television", "Серіали"),
        MainMenuId::Shuffle => lang.tr("Shuffle All", "Перемішати все"),
    }
}

/// Shared catalog keys used across UIPod menus, library views, file manager, DSP, streaming, and HUD modals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StrKey {
    // Core & Common
    Settings,
    NowPlaying,
    AllSongs,
    UnknownArtist,
    UnknownAlbum,
    UnknownGenre,
    NoMusicFound,
    NothingToResume,
    ScanningLibrary,
    RescanLibrary,
    Confirm,
    Cancel,
    On,
    Off,
    Never,
    Custom,
    Brightness,
    Active,

    // File Manager & Browse
    Open,
    PlayFolder,
    ShuffleFolder,
    Rename,
    Delete,
    DeleteConfirmTitle,
    ItemRenamed,
    ItemDeleted,
    EmptyFolder,

    // Queue & Playlists
    Queue,
    QueueEmpty,
    Play,
    Shuffle,
    PlayNow,
    PlayNext,
    PlayingNext,
    PlayShuffled,
    AddedToQueue,
    AddToQueue,
    RemoveFromQueue,
    ClearUpcoming,
    ClearQueue,
    SaveAsPlaylist,
    SaveQueueAsPlaylist,
    PlaylistSaved,
    AddToPlaylist,
    AddedToPlaylist,
    AddPlaylistRow,
    CreatePlaylist,
    RenamePlaylist,
    EditPlaylist,
    RemoveFromPlaylist,
    DeletePlaylist,
    DeletePlaylistConfirm,
    SelectPlaylist,
    EmptyPlaylist,

    // Chiptune, MIDI & SoundFonts
    Channels,
    ApuChannels,
    EndlessLoop,
    EnableAllChannels,
    SoundFont,
    DefaultSoundFont,
    SoundFontApplied,

    // Equalizer & AutoEQ
    Equalizer,
    GraphicEqualizer,
    AutoEq,
    AutoEqSearch,
    DownloadingAutoEq,
    AutoEqApplied,
    BrowseEqPresets,
    EqPresetSaved,
    ResetEq,
    NoPresetsFound,

    // Chapters, Bookmarks, Podcasts & Audiobooks
    Chapters,
    BookmarkSaved,
    ResumePlayback,
    StartFromBeginning,
    Podcasts,
    NoPodcastsFound,
    Audiobooks,
    NoAudiobooksFound,

    // Navidrome, Jellyfin, Movies/TV & Downloads
    Sources,
    ActiveSource,
    SourceLocal,
    OfflineMode,
    OfflineModeEnabled,
    ServerUrl,
    Username,
    Password,
    AudioQuality,
    VideoQuality,
    AllowSelfSigned,
    SyncNow,
    ConfigureServerFirst,
    SyncingNavidrome,
    SyncingJellyfin,
    Series,
    Seasons,
    Episodes,
    NoSeriesFound,
    NoVideosFound,
    Buffering,
    Download,
    DownloadForOffline,
    RemoveOfflineCopy,
    OfflineCopyRemoved,
    Downloading,
    Downloads,
    NoDownloads,
    CancelDownload,
    DownloadsCancelled,
    ClearFinishedDownloads,

    // Accounts: Last.fm & ListenBrainz
    Accounts,
    Scrobbling,
    Account,
    SignedIn,
    NotSignedIn,
    NotSet,
    LastFmSignIn,
    SignInQr,
    SignInPassword,
    SignInToken,
    ScrobbleStreaming,
    SyncCachedScrobbles,
    ClearCachedScrobbles,
    ClearScrobblesConfirm,
    NoCachedScrobbles,
    SignOut,
    SignOutLastFmConfirm,
    SignOutListenBrainzConfirm,
    UserToken,
    SyncingLastFm,
    SyncingListenBrainz,

    // Sound, Output Sink & DSP
    Sound,
    OutputSink,
    OutputSpeaker,
    OutputHeadphones,
    OutputBluetooth,
    OutputUsbDac,
    DirectDac,
    HeadphoneWarmth,
    WarmthSubtle,
    WarmthWarm,
    WarmthDeep,
    PlaybackSpeed,
    Balance,
    Crossfeed,
    Effects,
    CrossfadeAutoDj,
    MenuClick,

    // Power, Hardware & Lifecycle
    Power,
    DisplayPoweroff,
    IdlePoweroff,
    SleepTimer,
    CpuFrequency,
    ChargeLimit,
    UsbMtp,
    UsbMtpActive,
    UsbMtpIdle,
    MinimizeToBackground,
    QuitUipod,
    Exit,
    HoldLocked,
}

#[inline]
pub const fn t(lang: Lang, key: StrKey) -> &'static str {
    match key {
        StrKey::Settings => lang.tr("Settings", "Налаштування"),
        StrKey::NowPlaying => lang.tr("Now Playing", "Програється"),
        StrKey::AllSongs => lang.tr("All Songs", "Усі пісні"),
        StrKey::UnknownArtist => lang.tr("Unknown Artist", "Невідомий артист"),
        StrKey::UnknownAlbum => lang.tr("Unknown Album", "Невідомий альбом"),
        StrKey::UnknownGenre => lang.tr("Unknown Genre", "Невідомий жанр"),
        StrKey::NoMusicFound => lang.tr("No music found", "Музику не знайдено"),
        StrKey::NothingToResume => lang.tr("Nothing to resume", "Немає відтворення"),
        StrKey::ScanningLibrary => lang.tr("Scanning Library", "Сканування бібліотеки"),
        StrKey::RescanLibrary => lang.tr("Rescan Library", "Оновити бібліотеку"),
        StrKey::Confirm => lang.tr("Confirm", "Підтвердити"),
        StrKey::Cancel => lang.tr("Cancel", "Скасувати"),
        StrKey::On => lang.tr("On", "Увімк."),
        StrKey::Off => lang.tr("Off", "Вимк."),
        StrKey::Never => lang.tr("Never", "Ніколи"),
        StrKey::Custom => lang.tr("Custom", "Власна"),
        StrKey::Brightness => lang.tr("Brightness", "Яскравість"),
        StrKey::Active => lang.tr("Active", "Активний"),

        StrKey::Open => lang.tr("Open", "Відкрити"),
        StrKey::PlayFolder => lang.tr("Play Folder", "Відтворити теку"),
        StrKey::ShuffleFolder => lang.tr("Shuffle Folder", "Перемішати теку"),
        StrKey::Rename => lang.tr("Rename", "Перейменувати"),
        StrKey::Delete => lang.tr("Delete", "Видалити"),
        StrKey::DeleteConfirmTitle => lang.tr("Delete this item?", "Видалити цей елемент?"),
        StrKey::ItemRenamed => lang.tr("Renamed", "Перейменовано"),
        StrKey::ItemDeleted => lang.tr("Deleted", "Видалено"),
        StrKey::EmptyFolder => lang.tr("(Empty folder)", "(Порожня тека)"),

        StrKey::Queue => lang.tr("Queue", "Черга"),
        StrKey::QueueEmpty => lang.tr("Queue is empty", "Черга порожня"),
        StrKey::Play => lang.tr("Play", "Відтворити"),
        StrKey::Shuffle => lang.tr("Shuffle", "Перемішати"),
        StrKey::PlayNow => lang.tr("Play Now", "Відтворити зараз"),
        StrKey::PlayNext => lang.tr("Play Next", "Грати наступним"),
        StrKey::PlayingNext => lang.tr("Playing next", "Гратиме наступним"),
        StrKey::PlayShuffled => lang.tr("Play Shuffled", "Грати випадково"),
        StrKey::AddedToQueue => lang.tr("Added to Queue", "Додано в чергу"),
        StrKey::AddToQueue => lang.tr("Add to Queue", "Додати в чергу"),
        StrKey::RemoveFromQueue => lang.tr("Remove from Queue", "Видалити з черги"),
        StrKey::ClearUpcoming => lang.tr("Clear Upcoming", "Очистити наступні"),
        StrKey::ClearQueue => lang.tr("Clear Queue", "Очистити чергу"),
        StrKey::SaveAsPlaylist => lang.tr("Save as Playlist...", "Зберегти як плейлист..."),
        StrKey::SaveQueueAsPlaylist => {
            lang.tr("Save Queue as Playlist...", "Зберегти чергу як плейлист...")
        }
        StrKey::PlaylistSaved => lang.tr("Playlist saved", "Плейлист збережено"),
        StrKey::AddToPlaylist => lang.tr("Add to Playlist", "Додати до плейлиста"),
        StrKey::AddedToPlaylist => lang.tr("Added to playlist", "Додано до плейлиста"),
        StrKey::AddPlaylistRow => lang.tr("+ Add Playlist", "+ Додати плейлист"),
        StrKey::CreatePlaylist => lang.tr("Create Playlist", "Створити плейлист"),
        StrKey::RenamePlaylist => lang.tr("Rename Playlist", "Перейменувати плейлист"),
        StrKey::EditPlaylist => lang.tr("Edit Playlist", "Редагувати плейлист"),
        StrKey::RemoveFromPlaylist => lang.tr("Remove from Playlist", "Прибрати з плейлиста"),
        StrKey::DeletePlaylist => lang.tr("Delete Playlist", "Видалити плейлист"),
        StrKey::DeletePlaylistConfirm => lang.tr("Delete playlist?", "Видалити плейлист?"),
        StrKey::SelectPlaylist => lang.tr("Select Playlist", "Оберіть плейлист"),
        StrKey::EmptyPlaylist => lang.tr("(Empty playlist)", "(Плейлист порожній)"),

        StrKey::Channels => lang.tr("Channels", "Канали"),
        StrKey::ApuChannels => lang.tr("APU Channels", "Канали APU"),
        StrKey::EndlessLoop => lang.tr("Endless Loop", "Нескінченний цикл"),
        StrKey::EnableAllChannels => lang.tr("Enable All Channels", "Увімкнути всі канали"),
        StrKey::SoundFont => lang.tr("SoundFont", "Саундфонт"),
        StrKey::DefaultSoundFont => {
            lang.tr("Default (Mobile_0100_base.sf2)", "Типовий (Mobile_0100_base.sf2)")
        }
        StrKey::SoundFontApplied => lang.tr("SoundFont applied", "Саундфонт застосовано"),

        StrKey::Equalizer => lang.tr("Equalizer", "Еквалайзер"),
        StrKey::GraphicEqualizer => lang.tr("Graphic Equalizer", "Графічний еквалайзер"),
        StrKey::AutoEq => lang.tr("AutoEQ", "AutoEQ"),
        StrKey::AutoEqSearch => lang.tr("Search", "Пошук"),
        StrKey::DownloadingAutoEq => lang.tr("Downloading AutoEQ...", "Завантаження AutoEQ..."),
        StrKey::AutoEqApplied => lang.tr("Saved & Applied", "Збережено й застосовано"),
        StrKey::BrowseEqPresets => lang.tr("Browse Presets", "Пресети EQ"),
        StrKey::EqPresetSaved => lang.tr("EQ preset saved", "Пресет EQ збережено"),
        StrKey::ResetEq => lang.tr("Reset EQ", "Скинути EQ"),
        StrKey::NoPresetsFound => lang.tr("(No presets found)", "(Пресети не знайдено)"),

        StrKey::Chapters => lang.tr("Chapters", "Розділи"),
        StrKey::BookmarkSaved => lang.tr("Bookmark saved", "Закладку збережено"),
        StrKey::ResumePlayback => lang.tr("Resume", "Продовжити"),
        StrKey::StartFromBeginning => lang.tr("Start from Beginning", "Почати спочатку"),
        StrKey::Podcasts => lang.tr("Podcasts", "Подкасти"),
        StrKey::NoPodcastsFound => lang.tr("No podcasts found", "Подкасти не знайдено"),
        StrKey::Audiobooks => lang.tr("Audiobooks", "Аудіокниги"),
        StrKey::NoAudiobooksFound => {
            lang.tr("No audiobooks (.m4b) found", "Аудіокниги (.m4b) не знайдено")
        }

        StrKey::Sources => lang.tr("Sources", "Джерела"),
        StrKey::ActiveSource => lang.tr("Active Source", "Активне джерело"),
        StrKey::SourceLocal => lang.tr("MicroSD (Local)", "MicroSD (Локально)"),
        StrKey::OfflineMode => lang.tr("Offline Mode", "Офлайн-режим"),
        StrKey::OfflineModeEnabled => lang.tr("Offline Mode enabled", "Увімкнено офлайн-режим"),
        StrKey::ServerUrl => lang.tr("Server URL", "Адреса сервера"),
        StrKey::Username => lang.tr("Username", "Користувач"),
        StrKey::Password => lang.tr("Password", "Пароль"),
        StrKey::AudioQuality => lang.tr("Audio Quality", "Якість аудіо"),
        StrKey::VideoQuality => lang.tr("Video Quality", "Якість відео"),
        StrKey::AllowSelfSigned => lang.tr("Allow Self-Signed TLS", "Самопідписані сертифікати"),
        StrKey::SyncNow => lang.tr("Sync Now", "Синхронізувати зараз"),
        StrKey::ConfigureServerFirst => {
            lang.tr("Configure server URL first", "Спочатку вкажіть адресу сервера")
        }
        StrKey::SyncingNavidrome => lang.tr("Syncing Navidrome", "Синхронізація Navidrome"),
        StrKey::SyncingJellyfin => lang.tr("Syncing Jellyfin", "Синхронізація Jellyfin"),
        StrKey::Series => lang.tr("Television", "Серіали"),
        StrKey::Seasons => lang.tr("Seasons", "Сезони"),
        StrKey::Episodes => lang.tr("Episodes", "Епізоди"),
        StrKey::NoSeriesFound => lang.tr(
            "Connect Jellyfin or add TV folders",
            "Підключіть Jellyfin або додайте теки серіалів",
        ),
        StrKey::NoVideosFound => lang.tr("No videos found", "Відео не знайдено"),
        StrKey::Buffering => lang.tr("Buffering...", "Підвантаження..."),
        StrKey::Download => lang.tr("Download", "Завантажити"),
        StrKey::DownloadForOffline => lang.tr("Download for Offline", "Завантажити офлайн"),
        StrKey::RemoveOfflineCopy => {
            lang.tr("Remove Offline Copy", "Видалити офлайн-копію")
        }
        StrKey::OfflineCopyRemoved => {
            lang.tr("Offline copy removed", "Офлайн-копію видалено")
        }
        StrKey::Downloading => lang.tr("Downloading", "Завантаження"),
        StrKey::Downloads => lang.tr("Downloads", "Завантаження"),
        StrKey::NoDownloads => lang.tr("(No downloads)", "(Немає завантажень)"),
        StrKey::CancelDownload => lang.tr("Cancel Download", "Скасувати завантаження"),
        StrKey::DownloadsCancelled => {
            lang.tr("Downloads cancelled", "Завантаження скасовано")
        }
        StrKey::ClearFinishedDownloads => lang.tr("Clear Finished", "Очистити завершені"),

        StrKey::Accounts => lang.tr("Accounts", "Акаунти"),
        StrKey::Scrobbling => lang.tr("Scrobbling", "Скроблінг"),
        StrKey::Account => lang.tr("Account", "Акаунт"),
        StrKey::SignedIn => lang.tr("Signed in", "Вхід виконано"),
        StrKey::NotSignedIn => lang.tr("Not signed in", "Не здійснено вхід"),
        StrKey::NotSet => lang.tr("Not set", "Не задано"),
        StrKey::LastFmSignIn => lang.tr("Last.fm Sign In", "Вхід у Last.fm"),
        StrKey::SignInQr => lang.tr("Sign In via QR / Browser", "Вхід за QR / браузером"),
        StrKey::SignInPassword => lang.tr("Sign In with Password", "Вхід за логіном і паролем"),
        StrKey::SignInToken => lang.tr("Sign In with Token", "Вхід за токеном"),
        StrKey::ScrobbleStreaming => lang.tr("Scrobble Streaming", "Скроблити стрімінг"),
        StrKey::SyncCachedScrobbles => {
            lang.tr("Sync Cached Scrobbles", "Відправити кеш скроблів")
        }
        StrKey::ClearCachedScrobbles => {
            lang.tr("Clear Cached Scrobbles", "Очистити кеш скроблів")
        }
        StrKey::ClearScrobblesConfirm => {
            lang.tr("Clear cached scrobbles?", "Очистити кеш скроблів?")
        }
        StrKey::NoCachedScrobbles => lang.tr("No cached scrobbles", "Кеш скроблів порожній"),
        StrKey::SignOut => lang.tr("Sign Out", "Вийти"),
        StrKey::SignOutLastFmConfirm => lang.tr("Sign out of Last.fm?", "Вийти з Last.fm?"),
        StrKey::SignOutListenBrainzConfirm => {
            lang.tr("Sign out of ListenBrainz?", "Вийти з ListenBrainz?")
        }
        StrKey::UserToken => lang.tr("User Token", "Токен користувача"),
        StrKey::SyncingLastFm => lang.tr("Syncing Last.fm...", "Синхронізація Last.fm..."),
        StrKey::SyncingListenBrainz => {
            lang.tr("Syncing ListenBrainz...", "Синхронізація ListenBrainz...")
        }

        StrKey::Sound => lang.tr("Sound", "Звук"),
        StrKey::OutputSink => lang.tr("Output", "Вихід звуку"),
        StrKey::OutputSpeaker => lang.tr("Speaker", "Динамік"),
        StrKey::OutputHeadphones => lang.tr("3.5mm Headphones", "Навушники 3.5 мм"),
        StrKey::OutputBluetooth => lang.tr("Bluetooth", "Bluetooth"),
        StrKey::OutputUsbDac => lang.tr("USB-C DAC", "USB-C ЦАП"),
        StrKey::DirectDac => lang.tr("Direct DAC", "Прямий ЦАП"),
        StrKey::HeadphoneWarmth => lang.tr("Headphone Warmth", "Теплота навушників"),
        StrKey::WarmthSubtle => lang.tr("Subtle (+2.5 dB)", "М'який (+2.5 дБ)"),
        StrKey::WarmthWarm => lang.tr("Warm (+4.0 dB)", "Теплий (+4.0 дБ)"),
        StrKey::WarmthDeep => lang.tr("Deep (+6.0 dB)", "Глибокий (+6.0 дБ)"),
        StrKey::PlaybackSpeed => lang.tr("Speed", "Швидкість"),
        StrKey::Balance => lang.tr("Balance", "Баланс"),
        StrKey::Crossfeed => lang.tr("Crossfeed", "Кросфід"),
        StrKey::Effects => lang.tr("Effects", "Ефекти"),
        StrKey::CrossfadeAutoDj => lang.tr("Crossfade", "Кросфейд"),
        StrKey::MenuClick => lang.tr("Menu Click", "Звук кліку"),

        StrKey::Power => lang.tr("Power", "Живлення"),
        StrKey::DisplayPoweroff => lang.tr("Display Poweroff", "Вимкнення екрана"),
        StrKey::IdlePoweroff => lang.tr("Idle Poweroff", "Автовимкнення"),
        StrKey::SleepTimer => lang.tr("Sleep Timer", "Таймер сну"),
        StrKey::CpuFrequency => lang.tr("CPU Frequency", "Частота CPU"),
        StrKey::ChargeLimit => lang.tr("Charge Limit", "Ліміт заряду"),
        StrKey::UsbMtp => lang.tr("USB MTP", "USB MTP"),
        StrKey::UsbMtpActive => lang.tr("Active", "Активний"),
        StrKey::UsbMtpIdle => lang.tr("Disconnected", "Відключено"),
        StrKey::MinimizeToBackground => lang.tr("Minimize to Background", "Згорнути у фон"),
        StrKey::QuitUipod => lang.tr("Quit UIPod", "Вийти з UIPod"),
        StrKey::Exit => lang.tr("Exit", "Вихід"),
        StrKey::HoldLocked => lang.tr("Hold Switch On", "Блокування увімкнено"),
    }
}
