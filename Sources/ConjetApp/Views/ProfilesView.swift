import AppKit
import ConjetAppCore
import ConjetCore
import SwiftUI

struct ProfilesView: View {
    @EnvironmentObject private var app: ConjetAppState
    @State private var searchText = ""

    private var filteredProfiles: [ConjetProfileContext] {
        let query = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return app.snapshot.profileContexts }
        return app.snapshot.profileContexts.filter { profile in
            profile.name.localizedCaseInsensitiveContains(query)
                || profile.homePath.localizedCaseInsensitiveContains(query)
                || profile.dockerSocketPath.localizedCaseInsensitiveContains(query)
                || profile.daemonSocketPath.localizedCaseInsensitiveContains(query)
        }
    }

    private var selectedProfile: ConjetProfileContext? {
        filteredProfiles.first { $0.name == app.selectedProfileName }
            ?? filteredProfiles.first { $0.isCurrent }
            ?? filteredProfiles.first
    }

    private var headerSubtitle: String {
        if let current = app.currentProfileContext {
            return "current \(current.name) - \(app.snapshot.profileContexts.count) available"
        }
        return "\(app.snapshot.profileContexts.count) available"
    }

    var body: some View {
        VStack(spacing: 0) {
            HeaderView(
                title: "Profiles",
                subtitle: headerSubtitle,
                systemImage: "person.crop.square"
            )
            Divider()

            ResourceSplitView {
                ProfileMasterPanel(
                    profiles: filteredProfiles,
                    totalCount: app.snapshot.profileContexts.count,
                    searchText: $searchText,
                    selection: $app.selectedProfileName
                )
            } detail: {
                if let profile = selectedProfile {
                    ProfileDetail(profile: profile, currentProfile: app.currentProfileContext)
                } else {
                    EmptyStateView(
                        systemImage: searchText.isEmpty ? "person.crop.square" : "magnifyingglass",
                        title: searchText.isEmpty ? "No Profiles" : "No Results",
                        message: searchText.isEmpty
                            ? "Profile context will appear after the runtime snapshot loads."
                            : "Try a different profile name or runtime path."
                    )
                }
            }
        }
        .background(WorkbenchPalette.contentBackground)
        .confirmationDialog(
            "Restart Profile?",
            isPresented: $app.showProfileRestartPrompt,
            titleVisibility: .visible
        ) {
            Button("Restart Now") {
                Task { await app.restartPendingProfileNow() }
            }
            Button("Restart Later", role: .cancel) {
                app.restartPendingProfileLater()
            }
        } message: {
            if let profile = app.pendingRestartProfileName {
                Text("Saved settings require restarting \(profile).")
            }
        }
    }
}

private struct ProfileMasterPanel: View {
    let profiles: [ConjetProfileContext]
    let totalCount: Int
    @Binding var searchText: String
    @Binding var selection: String?

    var body: some View {
        VStack(spacing: 0) {
            PanelHeader(title: "Profiles", subtitle: "\(profiles.count) shown")
            SearchField(placeholder: "Search profiles", text: $searchText)
                .padding(.horizontal, 14)
                .padding(.bottom, 10)

            Divider()

            if profiles.isEmpty {
                EmptyStateView(
                    systemImage: totalCount == 0 ? "person.crop.square" : "magnifyingglass",
                    title: totalCount == 0 ? "No Profiles" : "No Results",
                    message: totalCount == 0
                        ? "Profile context will appear after the runtime snapshot loads."
                        : "Try a different profile name or runtime path."
                )
            } else {
                List(selection: $selection) {
                    ForEach(profiles) { profile in
                        ProfileRow(profile: profile)
                            .tag(profile.name)
                            .listRowInsets(EdgeInsets(top: 6, leading: 12, bottom: 6, trailing: 12))
                    }
                }
                .listStyle(.inset)
                .scrollContentBackground(.hidden)
            }

            Divider()
            CreateProfilePanel()
        }
    }
}

private struct CreateProfilePanel: View {
    @EnvironmentObject private var app: ConjetAppState

    private var trimmedProfileName: String {
        app.newProfileName.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private var canSubmit: Bool {
        !trimmedProfileName.isEmpty && app.activeCommandLabel == nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Create")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            TextField("Profile name", text: $app.newProfileName)
                .textFieldStyle(.roundedBorder)

            HStack(spacing: 8) {
                Spacer()
                CommandBarButton(title: "Create", systemImage: "plus") {
                    Task { await app.createProfile(switchToNew: false) }
                }
                .disabled(!canSubmit)
                CommandBarButton(title: "Create & Use", systemImage: "checkmark.circle") {
                    Task { await app.createProfile(switchToNew: true) }
                }
                .disabled(!canSubmit)
            }

            if let message = app.profileActionMessage {
                Text(message)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            if let error = app.profileActionError {
                Text(error)
                    .font(.caption2)
                    .foregroundStyle(.red)
                    .lineLimit(2)
            }
        }
        .padding(12)
        .background(.regularMaterial)
    }
}

private struct ProfileRow: View {
    let profile: ConjetProfileContext

    var body: some View {
        HStack(spacing: 10) {
            ResourceIcon(
                systemImage: profile.isCurrent ? "person.crop.square.fill" : "person.crop.square",
                tint: profile.isCurrent ? .blue : .secondary,
                size: 28
            )
            VStack(alignment: .leading, spacing: 3) {
                Text(profile.name)
                    .font(.callout.weight(.semibold))
                    .lineLimit(1)
                Text(profile.homePath.isEmpty ? "profile context unavailable" : profile.homePath)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                if !profile.dockerSocketPath.isEmpty {
                    Text(profile.dockerSocketPath)
                        .font(.caption2.monospaced())
                        .foregroundStyle(.tertiary)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 8)
            StatusBadge(text: profile.statusText, state: profile.isCurrent ? .good : .neutral)
        }
    }
}

private struct ProfileDetail: View {
    @EnvironmentObject private var app: ConjetAppState
    let profile: ConjetProfileContext
    let currentProfile: ConjetProfileContext?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 12) {
                    ResourceIcon(
                        systemImage: profile.isCurrent ? "person.crop.square.fill" : "person.crop.square",
                        tint: profile.isCurrent ? .blue : .secondary,
                        size: 34
                    )
                    VStack(alignment: .leading, spacing: 3) {
                        Text(profile.name)
                            .font(.title3.weight(.semibold))
                            .lineLimit(1)
                        Text(profile.homePath.isEmpty ? "profile context unavailable" : profile.homePath)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                    Spacer()
                    CommandBarButton(title: "Use Profile", systemImage: "checkmark.circle") {
                        Task { await app.switchProfile(profile) }
                    }
                    .disabled(profile.isCurrent || app.activeCommandLabel != nil)
                    StatusBadge(text: profile.statusText, state: profile.isCurrent ? .good : .neutral)
                }

                InspectorSection("Profile Context") {
                    KeyValueRows(rows: [
                        ("Profile", profile.name),
                        ("Current", profile.isCurrent ? "yes" : "no"),
                        ("Root Home", profile.rootHomePath),
                        ("Home", profile.homePath),
                        ("Config", profile.configPath)
                    ])
                }

                ProfileConfigEditor(profile: profile)

                InspectorSection("Runtime Paths") {
                    KeyValueRows(rows: [
                        ("Run Directory", profile.runDirectoryPath),
                        ("Daemon Socket", profile.daemonSocketPath),
                        ("Docker Socket", profile.dockerSocketPath),
                        ("State", profile.stateDirectoryPath),
                        ("VM Manifest", profile.vmManifestPath)
                    ])
                }

                InspectorSection("Logs") {
                    KeyValueRows(rows: [
                        ("Directory", profile.logsDirectoryPath),
                        ("Daemon", profile.daemonLogPath),
                        ("VM Serial", profile.serialLogPath)
                    ])
                }

                if let currentProfile, currentProfile.name != profile.name {
                    InspectorSection("Active Runtime") {
                        KeyValueRows(rows: [
                            ("Profile", currentProfile.name),
                            ("Docker Socket", currentProfile.dockerSocketPath),
                            ("Daemon Socket", currentProfile.daemonSocketPath)
                        ])
                    }
                }
            }
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .topLeading)
        }
    }
}

private struct ProfileConfigEditor: View {
    @EnvironmentObject private var app: ConjetAppState
    let profile: ConjetProfileContext

    private var draft: Binding<ProfileConfigDraft>? {
        guard app.profileConfigDraft?.profileName == profile.name else { return nil }
        return Binding(
            get: {
                app.profileConfigDraft ?? ProfileConfigDraft(profileName: profile.name, config: .default)
            },
            set: { app.profileConfigDraft = $0 }
        )
    }

    private var activeSharesDiffer: Bool {
        guard profile.isCurrent,
              let saved = app.savedProfileConfig,
              let active = app.snapshot.daemonResponse?.status?.config else { return false }
        return saved.sharedDirectories != active.sharedDirectories
            || saved.enableRemovableHostMounts != active.enableRemovableHostMounts
            || saved.enableHostMounts != active.enableHostMounts
    }

    var body: some View {
        InspectorSection("Settings") {
            if let draft {
                if app.pendingRestartProfileName == profile.name || activeSharesDiffer {
                    Label("Restart required", systemImage: "arrow.clockwise.circle")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
                ProfileConfigForm(draft: draft)
                    .onChange(of: draft.wrappedValue.runtime) { _, _ in
                        app.refreshProfileHostCapacity(for: profile)
                    }
                    .onChange(of: draft.wrappedValue.architecture) { _, _ in
                        app.refreshProfileHostCapacity(for: profile, switchingArchitecture: true)
                    }

                if let error = app.profileConfigError {
                    Text(error)
                        .font(.caption)
                        .foregroundStyle(.red)
                        .fixedSize(horizontal: false, vertical: true)
                        .textSelection(.enabled)
                }

                HStack(spacing: 8) {
                    if let message = app.profileConfigMessage {
                        Text(message)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .lineLimit(2)
                    }
                    Spacer(minLength: 8)
                    CommandBarButton(title: "Reload", systemImage: "arrow.clockwise") {
                        app.loadProfileConfig(profile, force: true)
                    }
                    .disabled(app.activeCommandLabel != nil)
                    CommandBarButton(title: "Save", systemImage: "square.and.arrow.down") {
                        Task { await app.saveProfileConfig() }
                    }
                    .disabled(app.activeCommandLabel != nil)
                }
            } else {
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.small)
                    Text(app.profileConfigError ?? "Loading settings")
                        .font(.caption)
                        .foregroundStyle(app.profileConfigError == nil ? Color.secondary : Color.red)
                }
            }
        }
        .task(id: profile.configPath) {
            app.loadProfileConfig(profile)
        }
    }
}

private struct ProfileConfigForm: View {
    @EnvironmentObject private var app: ConjetAppState
    @Binding var draft: ProfileConfigDraft
    @State private var sharedFolderError: String?

    private var isNativeDocker: Bool {
        ConjetContainerRuntimeKind.parse(draft.runtime) == .nativeDocker
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            ConfigGroup("VM") {
                ConfigGrid {
                    NumberField(
                        title: "CPUs",
                        value: $draft.vmCPUs,
                        range: app.profileHostCapacity.map { "1–\($0.cpuCount)" }
                    )
                    NumberField(
                        title: "Disk GiB",
                        value: $draft.diskGiB,
                        range: app.profileHostCapacity.map { "\($0.minimumDiskGiB)–\($0.diskGiB)" }
                    )
                    FieldStack("Architecture") {
                        Picker("Architecture", selection: $draft.architecture) {
                            Text("ARM64 · HVF").tag("aarch64")
                            Text("x86_64 · QEMU").tag("x86_64")
                        }
                        .labelsHidden()
                    }
                }

                MemorySliderField(memoryMiB: $draft.memoryMiB, bounds: app.profileMemoryBounds)

                ConfigGrid {
                    if !isNativeDocker && draft.vmBackend != .qemu {
                        FieldStack("Memory Profile") {
                            Picker("Memory Profile", selection: $draft.memoryProfile) {
                                ForEach(ConjetMemoryProfile.allCases, id: \.self) { profile in
                                    Text(label(profile.rawValue)).tag(profile)
                                }
                            }
                            .labelsHidden()
                        }
                        FieldStack("Energy") {
                            Picker("Energy", selection: $draft.energyMode) {
                                ForEach(ConjetEnergyMode.allCases, id: \.self) { mode in
                                    Text(label(mode.rawValue)).tag(mode)
                                }
                            }
                            .labelsHidden()
                        }
                    }
                    FieldStack("Runtime") {
                        if draft.vmBackend == .qemu && ConjetContainerRuntimeKind.parse(draft.runtime) != .ociDirect {
                            Text("Docker Engine · x86_64")
                        } else {
                            Picker("Runtime", selection: $draft.runtime) {
                                ForEach(ConjetContainerRuntimeKind.allCases, id: \.self) { runtime in
                                    Text(label(runtime.rawValue)).tag(runtime.rawValue)
                                }
                            }
                            .labelsHidden()
                        }
                    }
                }

                ToggleGrid {
                    if draft.vmBackend == .qemu {
                        Toggle("Guest Shell", isOn: $draft.sshEnabled)
                    } else {
                        Toggle(isNativeDocker ? "Profile Bind Mounts" : "Host Mounts", isOn: $draft.enableHostMounts)
                    }
                    Toggle("Removable Mounts", isOn: $draft.enableRemovableHostMounts)
                }

                if draft.architecture == "x86_64" {
                    Text("QEMU and Lima use a separate disk, host networking and loopback ports. For faster AMD64 containers, select ARM64 and set the container platform.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if draft.networkEgressMode != .host || draft.networkBindPolicy != .secureLocal {
                        Button("Use Host Networking and Local Ports") {
                            draft.networkEgressMode = .host
                            draft.networkBindPolicy = .secureLocal
                        }
                    }
                    if !isNativeDocker && !draft.diskImagePath.isEmpty {
                        PathField(title: "Clear the custom disk path for QEMU", text: $draft.diskImagePath)
                    }
                } else if isNativeDocker {
                    Text("Binds can use approved host folders and the profile’s run/native-data/binds directory. Published ports use loopback. SSH requires the Docker appliance.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    PathField(title: "Disk Image", text: $draft.diskImagePath)
                }
            }

            Divider()

            ConfigGroup("Shared Folders") {
                ForEach(draft.sharedDirectories.indices, id: \.self) { index in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text(draft.sharedDirectories[index].path)
                                .help(draft.sharedDirectories[index].path)
                                .textSelection(.enabled)
                                .lineLimit(2)
                            Spacer()
                            Picker("Permission", selection: $draft.sharedDirectories[index].readOnly) {
                                Text("Read only").tag(true)
                                Text("Read and write").tag(false)
                            }
                            .frame(width: 150)
                            .labelsHidden()
                            Button("Remove", role: .destructive) {
                                draft.sharedDirectories.remove(at: index)
                            }
                        }
                        if let error = folderError(draft.sharedDirectories[index]) {
                            Text(error).font(.caption).foregroundStyle(.red)
                        }
                    }
                }
                if draft.sharedDirectories.isEmpty {
                    Text("No host folders approved").foregroundStyle(.secondary)
                }
                Button("Add Folder…") { addSharedFolder() }
                if let sharedFolderError {
                    Text(sharedFolderError).font(.caption).foregroundStyle(.red)
                }
                Text("Changes apply after the profile restarts. Saving leaves running workloads unchanged.")
                    .font(.caption).foregroundStyle(.secondary)
            }

            Divider()

            ConfigGroup("Daemon") {
                ConfigGrid {
                    NumberField(title: "Quiet Stop Min", value: $draft.quietStopMinutes)
                    PathField(title: "Socket", text: $draft.socketPath)
                }
                if !isNativeDocker && draft.vmBackend != .qemu {
                    PathField(title: "Core Repo", text: $draft.conjetCoreRepository)
                }
            }

            if !isNativeDocker && draft.vmBackend != .qemu {
                Divider()

                ConfigGroup("Network") {
                    FieldStack("Internet Access") {
                        Picker("Internet Access", selection: $draft.networkEgressMode) {
                            ForEach(ConjetNetworkEgressMode.allCases, id: \.self) { mode in
                                Text(mode.displayName).tag(mode)
                            }
                        }
                        .labelsHidden()
                        Text("Applies at the next VM start. Host networking follows your Mac's VPN routes and DNS.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    ConfigGrid {
                        FieldStack("Bind") {
                            Picker("Bind", selection: $draft.networkBindPolicy) {
                                ForEach(ConjetNetworkBindPolicy.allCases, id: \.self) { policy in
                                    Text(label(policy.rawValue)).tag(policy)
                                }
                            }
                            .labelsHidden()
                        }
                        FieldStack("Proxy") {
                            Picker("Proxy", selection: $draft.networkProxyEngine) {
                                ForEach(ConjetNetworkProxyEngine.allCases, id: \.self) { engine in
                                    Text(label(engine.rawValue)).tag(engine)
                                }
                            }
                            .labelsHidden()
                        }
                        FieldStack("Bridge") {
                            Picker("Bridge", selection: $draft.networkBridgeEngine) {
                                ForEach(ConjetNetworkBridgeEngine.allCases, id: \.self) { engine in
                                    Text(label(engine.rawValue)).tag(engine)
                                }
                            }
                            .labelsHidden()
                        }
                    }
                    PathField(title: "LAN CIDRs", text: $draft.networkLANAllowedCIDRs)
                    PathField(title: "LAN Ports", text: $draft.networkLANAllowedPorts)
                }

                Divider()

                ConfigGroup("SSH") {
                    ConfigGrid {
                        Toggle("Enabled", isOn: $draft.sshEnabled)
                        FieldStack("Transport") {
                            Picker("Transport", selection: $draft.sshTransport) {
                                Text("proxy-command").tag("proxy-command")
                                Text("tcp").tag("tcp")
                            }
                            .labelsHidden()
                        }
                        Toggle("TCP Fallback", isOn: $draft.sshAllowTCPFallback)
                    }
                }
            }
        }
    }

    private func folderError(_ entry: ConjetSharedDirectory) -> String? {
        do { _ = try entry.validated(); return nil }
        catch { return String(describing: error) }
    }

    private func addSharedFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Share Folder"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let entries = try ConjetSharedDirectory.validated(draft.sharedDirectories + [
                ConjetSharedDirectory(path: url.path, readOnly: true)
            ])
            draft.sharedDirectories = entries
            sharedFolderError = nil
        } catch {
            sharedFolderError = String(describing: error)
        }
    }

    private func label(_ value: String) -> String {
        value
            .replacingOccurrences(of: "-", with: " ")
            .split(separator: " ")
            .map { $0.capitalized }
            .joined(separator: " ")
    }
}

private struct ConfigGroup<Content: View>: View {
    let title: String
    @ViewBuilder var content: Content

    init(_ title: String, @ViewBuilder content: () -> Content) {
        self.title = title
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            content
        }
    }
}

private struct ConfigGrid<Content: View>: View {
    @ViewBuilder var content: Content

    private let columns = [
        GridItem(.adaptive(minimum: 138), spacing: 12, alignment: .leading)
    ]

    var body: some View {
        LazyVGrid(columns: columns, alignment: .leading, spacing: 8) {
            content
        }
    }
}

private struct ToggleGrid<Content: View>: View {
    @ViewBuilder var content: Content

    var body: some View {
        HStack(spacing: 16) {
            content
            Spacer(minLength: 0)
        }
    }
}

private struct FieldStack<Content: View>: View {
    let title: String
    @ViewBuilder var content: Content

    init(_ title: String, @ViewBuilder content: () -> Content) {
        self.title = title
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title)
                .font(.caption)
                .foregroundStyle(.secondary)
            content
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private struct NumberField: View {
    let title: String
    @Binding var value: Int
    var range: String?

    var body: some View {
        FieldStack(range.map { "\(title) (\($0))" } ?? title) {
            TextField(title, value: $value, format: .number.grouping(.never))
                .textFieldStyle(.roundedBorder)
        }
    }
}

private struct MemorySliderField: View {
    @Binding var memoryMiB: Int
    let bounds: ConjetProfileMemoryBounds

    private var sliderValue: Binding<Double> {
        Binding(
            get: { Double(bounds.clampedMiB(memoryMiB)) },
            set: { memoryMiB = Int($0.rounded()) }
        )
    }

    var body: some View {
        let current = ConjetHostCapacity.memorySize(memoryMiB)
        let maximum = ConjetHostCapacity.memorySize(bounds.maximumMiB)
        FieldStack("Memory MiB") {
            HStack(spacing: 8) {
                TextField("Memory MiB", value: $memoryMiB, format: .number.grouping(.never))
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 84)
                if bounds.minimumMiB < bounds.maximumMiB {
                    Slider(
                        value: sliderValue,
                        in: Double(bounds.minimumMiB)...Double(bounds.maximumMiB),
                        step: 512
                    )
                    .accessibilityLabel("Memory")
                    .accessibilityValue(current)
                }
                Text("\(current) of \(maximum)")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(bounds.clampedMiB(memoryMiB) == memoryMiB ? Color.secondary : Color.red)
            }
        }
    }
}

private struct PathField: View {
    let title: String
    @Binding var text: String

    var body: some View {
        FieldStack(title) {
            TextField(title, text: $text)
                .textFieldStyle(.roundedBorder)
        }
    }
}
