import Observation
import OriginCore
import SwiftUI

/// 遇到服务器标记的片头或片尾时怎么处理
enum SegmentSkip: String, CaseIterable, Identifiable {
    case ask
    case automatic
    case off

    var id: String { rawValue }

    var title: String {
        switch self {
        case .ask: "询问"
        case .automatic: "自动跳过"
        case .off: "关闭"
        }
    }
}

nonisolated enum LanguagePreference: String, CaseIterable, Identifiable {
    case auto
    case chinese
    case english
    case japanese
    case korean
    case french
    case german
    case spanish
    case portuguese
    case italian
    case russian
    case thai
    case none

    var id: String { rawValue }

    var title: String {
        switch self {
        case .auto: "自动"
        case .chinese: "中文"
        case .english: "英语"
        case .japanese: "日语"
        case .korean: "韩语"
        case .french: "法语"
        case .german: "德语"
        case .spanish: "西班牙语"
        case .portuguese: "葡萄牙语"
        case .italian: "意大利语"
        case .russian: "俄语"
        case .thai: "泰语"
        case .none: "关闭"
        }
    }

    /// 传入的可以是语言代码（zh、chi、zh-Hans），也可以是轨道标题（English (SDH)、简体中文）。
    /// 代码只看开头那一段，名称按整词比较，避免 en 命中 French、de 命中 Español de España。
    func matches(_ text: String?) -> Bool {
        languageMatches(language: core, text: text, systemLanguages: Locale.preferredLanguages)
    }

    /// 识别规则在 Rust 核心里，各平台共用
    var core: OriginCore.Language {
        switch self {
        case .auto: .auto
        case .chinese: .chinese
        case .english: .english
        case .japanese: .japanese
        case .korean: .korean
        case .french: .french
        case .german: .german
        case .spanish: .spanish
        case .portuguese: .portuguese
        case .italian: .italian
        case .russian: .russian
        case .thai: .thai
        case .none: .off
        }
    }
}

extension SegmentSkip {
    var core: OriginCore.SegmentSkip {
        switch self {
        case .ask: .ask
        case .automatic: .automatic
        case .off: .off
        }
    }

    init(_ core: OriginCore.SegmentSkip) {
        switch core {
        case .ask: self = .ask
        case .automatic: self = .automatic
        case .off: self = .off
        }
    }
}

extension LanguagePreference {
    init(_ core: OriginCore.Language) {
        self = Self.allCases.first { $0.core == core } ?? .auto
    }
}

/// 所有用户偏好。有哪些项、默认值、什么值合法、怎么保存都在 Rust 核心里；
/// 这里把它们摆成界面能绑定的属性，改动交给核心保存，再由核心的同步引擎送给别的设备。
@Observable
final class AppSettings {
    static let defaultRates = OriginCore.defaultRates()
    static let longPressRates = OriginCore.longPressRates()

    @ObservationIgnored private let core = Core.settings
    @ObservationIgnored weak var cloudSync: CloudSync?
    /// 正在把核心里的值摆回属性上，这时的属性变化不用再交回核心
    @ObservationIgnored private var isAdopting = false

    var hardwareDecode: Bool { didSet { commit() } }
    var defaultRate: Double { didSet { commit() } }
    var skipForward: Int { didSet { commit() } }
    var skipBackward: Int { didSet { commit() } }
    var autoPlayNext: Bool { didSet { commit() } }
    var autoResume: Bool { didSet { commit() } }
    var skipIntro: SegmentSkip { didSet { commit() } }
    var skipCredits: SegmentSkip { didSet { commit() } }
    var audioLanguage: LanguagePreference { didSet { commit() } }
    var subtitleLanguage: LanguagePreference { didSet { commit() } }
    var subtitleSize: Double { didSet { commit() } }
    var subtitleBottomPadding: Double { didSet { commit() } }
    var subtitleBackground: Bool { didSet { commit() } }
    var subtitleColorHex: String { didSet { commit() } }
    var tmdbEnabled: Bool { didSet { commit() } }
    var customTMDBToken: String {
        didSet {
            guard !isAdopting else { return }
            Core.sync.setTmdbToken(token: customTMDBToken)
        }
    }
    var longPressRate: Double { didSet { commit() } }
    /// 只管这台设备，不同步：手机想省流量，不该连带改掉别的设备。
    var cellularDownloads: Bool {
        didSet {
            commit()
            cellularDownloadsChanged?(cellularDownloads)
        }
    }
    @ObservationIgnored var cellularDownloadsChanged: ((Bool) -> Void)?

    init() {
        let values = core.values()
        hardwareDecode = values.hardwareDecode
        defaultRate = values.defaultRate
        skipForward = Int(values.skipForward)
        skipBackward = Int(values.skipBackward)
        autoPlayNext = values.autoPlayNext
        autoResume = values.autoResume
        skipIntro = SegmentSkip(values.skipIntro)
        skipCredits = SegmentSkip(values.skipCredits)
        audioLanguage = LanguagePreference(values.audioLanguage)
        subtitleLanguage = LanguagePreference(values.subtitleLanguage)
        subtitleSize = values.subtitleSize
        subtitleBottomPadding = values.subtitleBottomPadding
        subtitleBackground = values.subtitleBackground
        subtitleColorHex = values.subtitleColorHex
        tmdbEnabled = values.tmdbEnabled
        customTMDBToken = Core.sync.tmdbToken()
        longPressRate = values.longPressRate
        cellularDownloads = values.cellularDownloads
    }

    private var values: SettingsValues {
        SettingsValues(
            hardwareDecode: hardwareDecode, defaultRate: defaultRate,
            skipForward: Int64(skipForward), skipBackward: Int64(skipBackward),
            autoPlayNext: autoPlayNext, autoResume: autoResume,
            skipIntro: skipIntro.core, skipCredits: skipCredits.core,
            audioLanguage: audioLanguage.core, subtitleLanguage: subtitleLanguage.core,
            subtitleSize: subtitleSize, subtitleBottomPadding: subtitleBottomPadding,
            subtitleBackground: subtitleBackground, subtitleColorHex: subtitleColorHex,
            tmdbEnabled: tmdbEnabled, longPressRate: longPressRate, cellularDownloads: cellularDownloads
        )
    }

    /// 界面改了某个属性：交给核心保存。核心不接受的值、连带调整的项会摆回属性上
    private func commit() {
        guard !isAdopting else { return }
        finish(core.update(values: values, now: Date().timeIntervalSince1970))
    }

    private func finish(_ change: SettingsChange) {
        adopt(change.values)
        cloudSync?.settingsChanged(change.changed)
    }

    private func adopt(_ values: SettingsValues) {
        isAdopting = true
        defer { isAdopting = false }
        func set<Value: Equatable>(_ keyPath: ReferenceWritableKeyPath<AppSettings, Value>, _ value: Value) {
            if self[keyPath: keyPath] != value { self[keyPath: keyPath] = value }
        }
        set(\.hardwareDecode, values.hardwareDecode)
        set(\.defaultRate, values.defaultRate)
        set(\.skipForward, Int(values.skipForward))
        set(\.skipBackward, Int(values.skipBackward))
        set(\.autoPlayNext, values.autoPlayNext)
        set(\.autoResume, values.autoResume)
        set(\.skipIntro, SegmentSkip(values.skipIntro))
        set(\.skipCredits, SegmentSkip(values.skipCredits))
        set(\.audioLanguage, LanguagePreference(values.audioLanguage))
        set(\.subtitleLanguage, LanguagePreference(values.subtitleLanguage))
        set(\.subtitleSize, values.subtitleSize)
        set(\.subtitleBottomPadding, values.subtitleBottomPadding)
        set(\.subtitleBackground, values.subtitleBackground)
        set(\.subtitleColorHex, values.subtitleColorHex)
        set(\.tmdbEnabled, values.tmdbEnabled)
        set(\.longPressRate, values.longPressRate)
        set(\.cellularDownloads, values.cellularDownloads)
        set(\.customTMDBToken, Core.sync.tmdbToken())
    }

    /// 长按时实际用的倍速。播放中把倍速调到不低于长按倍速时，改用更快的一档。
    func longPressRate(over current: Double) -> Double {
        effectiveLongPressRate(setting: longPressRate, current: current)
    }

    /// 同步把别的设备的改动合并进来之后，把核心里的值摆回属性上
    func adoptFromCore() {
        adopt(core.values())
    }

    /// 播放、语言、字幕样式和元数据开关回到默认值，并像手动改动一样同步到其他设备。
    /// TMDB 访问令牌、服务器和下载不属于这里。
    func resetToDefaults() {
        finish(core.reset(now: Date().timeIntervalSince1970))
    }

    var subtitleColor: Color {
        get { Color(hex: subtitleColorHex) }
        set { subtitleColorHex = newValue.hexString }
    }

    var tmdbToken: String {
        customTMDBToken.isEmpty ? TMDBClient.bundledToken : customTMDBToken
    }
}

extension Color {
    init(hex: String) {
        let scanner = Scanner(string: hex.trimmingCharacters(in: CharacterSet(charactersIn: "#")))
        var value: UInt64 = 0
        scanner.scanHexInt64(&value)
        self.init(
            red: Double((value >> 16) & 0xFF) / 255,
            green: Double((value >> 8) & 0xFF) / 255,
            blue: Double(value & 0xFF) / 255
        )
    }

    var hexString: String {
        let c = resolve(in: EnvironmentValues())
        func byte(_ v: Float) -> Int { Int((max(0, min(1, v)) * 255).rounded()) }
        return String(format: "#%02X%02X%02X", byte(c.red), byte(c.green), byte(c.blue))
    }
}
