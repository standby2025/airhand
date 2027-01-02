import SwiftUI
import Observation

/// 快捷键（控制电脑时）：只存在控制端，按的是 W3C `KeyboardEvent.code`，用现有的按键协议发，被控端不用改。
/// 内置的 `id` 是它的文字键（`combo_copy`），`title` 为空时显示内置的名字（跟着语言变）；自己加的 `id` 以 `custom:` 开头
struct SavedShortcut: Codable, Identifiable, Equatable {
    var id: String
    var title: String?
    var codes: [String]

    /// 一个快捷键最多几个键
    static let maxKeys = 4
    private static let modifiers: Set<String> = ["ControlLeft", "ControlRight", "ShiftLeft", "ShiftRight",
                                                 "AltLeft", "AltRight", "MetaLeft", "MetaRight"]

    /// 自己加的（只有这些能删）
    var isCustom: Bool { id.hasPrefix("custom:") }

    /// 存得下来的：1–4 个键盘上的键
    var isValid: Bool { !codes.isEmpty && codes.count <= Self.maxKeys && codes.allSatisfy(Self.isKey) }

    func label() -> String { title ?? L.t(id) }

    static func custom() -> SavedShortcut { SavedShortcut(id: "custom:\(UUID().uuidString)", title: nil, codes: []) }

    /// 键盘上的键（W3C code 只有字母数字）：鼠标键、滚轮、手柄的按钮（`mouse:left`、`pad:a`）不行
    static func isKey(_ code: String) -> Bool {
        (1...32).contains(code.count) && code.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber) }
    }

    /// 修饰键放在前面：按顺序按下、倒序松开，先选了 C 再选 Ctrl 也是 Ctrl+C
    static func ordered(_ codes: [String]) -> [String] {
        codes.filter { modifiers.contains($0) } + codes.filter { !modifiers.contains($0) }
    }
}

/// 内置的快捷键：按被控端的系统（Mac 的复制是 ⌘C，Windows / Linux 是 Ctrl+C）
enum ShortcutProfiles {
    /// 有快捷键的系统：电脑。手机那边是系统操作（通知栏、截屏……）
    static func supports(_ os: OsKind) -> Bool { os == .mac || os == .windows || os == .linux }

    static func defaults(for os: OsKind) -> [SavedShortcut] {
        let items: [(String, [String])]
        switch os {
        case .mac:
            items = [("combo_cmd_tab", ["MetaLeft", "Tab"]), ("combo_spotlight", ["MetaLeft", "Space"]),
                     ("combo_mission_control", ["ControlLeft", "ArrowUp"]), ("combo_cmd_w", ["MetaLeft", "KeyW"]),
                     ("combo_cmd_q", ["MetaLeft", "KeyQ"]), ("combo_force_quit", ["MetaLeft", "AltLeft", "Escape"]),
                     ("combo_lock_mac", ["ControlLeft", "MetaLeft", "KeyQ"]), ("combo_screenshot_mac", ["MetaLeft", "ShiftLeft", "Digit5"]),
                     ("combo_copy_mac", ["MetaLeft", "KeyC"]), ("combo_paste_mac", ["MetaLeft", "KeyV"]),
                     ("combo_undo_mac", ["MetaLeft", "KeyZ"])]
        case .windows:
            items = [("combo_ctrl_alt_del", ["ControlLeft", "AltLeft", "Delete"]), ("combo_alt_tab", ["AltLeft", "Tab"]),
                     ("combo_win", ["MetaLeft"]), ("combo_win_d", ["MetaLeft", "KeyD"]),
                     ("combo_win_e", ["MetaLeft", "KeyE"]), ("combo_win_l", ["MetaLeft", "KeyL"]),
                     ("combo_alt_f4", ["AltLeft", "F4"]), ("combo_task_manager", ["ControlLeft", "ShiftLeft", "Escape"]),
                     ("combo_copy", ["ControlLeft", "KeyC"]), ("combo_paste", ["ControlLeft", "KeyV"]),
                     ("combo_undo", ["ControlLeft", "KeyZ"]), ("combo_print_screen", ["PrintScreen"])]
        case .linux:
            // 和 Windows 一样，去掉 Linux 上没有对应功能的 Win 系列和任务管理器
            items = [("combo_ctrl_alt_del", ["ControlLeft", "AltLeft", "Delete"]), ("combo_alt_tab", ["AltLeft", "Tab"]),
                     ("combo_alt_f4", ["AltLeft", "F4"]), ("combo_copy", ["ControlLeft", "KeyC"]),
                     ("combo_paste", ["ControlLeft", "KeyV"]), ("combo_undo", ["ControlLeft", "KeyZ"]),
                     ("combo_print_screen", ["PrintScreen"])]
        case .android, .ios, .unknown:
            items = []
        }
        return items.map { SavedShortcut(id: $0.0, title: nil, codes: $0.1) }
    }

    /// 按保存的顺序显示自定义和本系统的内置快捷键，缺失的内置项补在最后。
    static func merge(_ saved: [SavedShortcut]?, for os: OsKind) -> [SavedShortcut] {
        let presets = defaults(for: os)
        guard let saved else { return presets }
        let ids = Set(presets.map(\.id))
        let kept = saved.filter { ($0.isCustom || ids.contains($0.id)) && $0.isValid }
        let have = Set(kept.map(\.id))
        return kept + presets.filter { !have.contains($0.id) }
    }
}

/// 快捷键列表：按被控端的系统分开存（改 Mac 的不影响 Windows 的），只存改过的系统。
/// 菜单的快捷键页和键盘的快捷键面板都看这一份，一处改了另一处跟着变
@Observable final class ShortcutStore {
    static let shared = ShortcutStore()
    private static let file = "shortcuts.json"

    /// 系统（`OsKind.rawValue`）→ 保存的列表
    private(set) var profiles: [String: [SavedShortcut]]

    init() {
        profiles = SharedStore.read(Self.file, as: [String: [SavedShortcut]].self) ?? [:]
    }

    func list(for os: OsKind) -> [SavedShortcut] { ShortcutProfiles.merge(profiles[os.rawValue], for: os) }

    func save(_ items: [SavedShortcut], for os: OsKind) {
        profiles[os.rawValue] = items
        SharedStore.write(Self.file, profiles)
    }

    /// 改一个；新加的放在最后
    func upsert(_ item: SavedShortcut, for os: OsKind) {
        var items = list(for: os)
        if let i = items.firstIndex(where: { $0.id == item.id }) { items[i] = item } else { items.append(item) }
        save(items, for: os)
    }

    func move(_ index: Int, by offset: Int, for os: OsKind) {
        var items = list(for: os)
        let to = index + offset
        guard items.indices.contains(index), items.indices.contains(to) else { return }
        items.swapAt(index, to)
        save(items, for: os)
    }

    /// 只能删自己加的
    func delete(_ item: SavedShortcut, for os: OsKind) {
        guard item.isCustom else { return }
        save(list(for: os).filter { $0.id != item.id }, for: os)
    }
}

/// 添加 / 编辑一个快捷键：名字和按键（选键时名字还空着就先填上按键）。名字和内置的一样时不存，换了语言跟着变
struct ShortcutEditor: View {
    let original: SavedShortcut
    let os: OsKind
    let save: (SavedShortcut) -> Void
    let close: (() -> Void)?
    @Environment(\.dismiss) private var dismiss
    @State private var title: String
    @State private var codes: [String]
    @State private var picking = false

    init(shortcut: SavedShortcut, os: OsKind, save: @escaping (SavedShortcut) -> Void,
         close: (() -> Void)? = nil) {
        original = shortcut
        self.os = os
        self.save = save
        self.close = close
        _title = State(initialValue: shortcut.title ?? (shortcut.isCustom ? "" : L.t(shortcut.id)))
        _codes = State(initialValue: shortcut.codes)
    }

    private var name: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func keysLabel(_ codes: [String]) -> String {
        codes.map { GameItem.keyLabel($0, os: os) }.joined(separator: " + ")
    }

    var body: some View {
        NavigationStack {
            Form {
                TextField(L.t("shortcut_name"), text: $title)
                Button {
                    picking = true
                } label: {
                    HStack {
                        Text(L.t("shortcut_keys"))
                        Spacer()
                        Text(codes.isEmpty ? L.t("shortcut_pick") : keysLabel(codes))
                            .foregroundStyle(Theme.sub)
                    }
                }
            }
            .scrollContentBackground(.hidden)
            .background(Theme.bg)
            .navigationTitle(L.t(original.codes.isEmpty ? "shortcut_add" : "shortcut_edit"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(L.t("cancel")) { finish() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button(L.t("ok")) {
                        var item = original
                        item.title = !original.isCustom && name == L.t(original.id) ? nil : name
                        item.codes = codes
                        save(item)
                        finish()
                    }
                    .disabled(name.isEmpty || codes.isEmpty)
                }
            }
        }
        .sheet(isPresented: $picking) {
            KeyPicker(initial: codes, os: os, keyboardOnly: true, maxKeys: SavedShortcut.maxKeys) { picked in
                let ordered = SavedShortcut.ordered(picked)
                codes = ordered
                if name.isEmpty { title = keysLabel(ordered) }
            }
        }
        .preferredColorScheme(.dark)
    }

    private func finish() {
        if let close { close() } else { dismiss() }
    }
}
