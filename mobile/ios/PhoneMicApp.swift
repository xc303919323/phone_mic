import AVFoundation
import CoreBluetooth
import SwiftUI
import UIKit

private enum PhoneLanguage: String, CaseIterable {
    case system, chinese = "zh-Hans", english = "en"

    func title(in language: PhoneLanguage) -> String {
        switch self {
        case .system: return language.text("跟随系统")
        case .chinese: return "简体中文"
        case .english: return "English"
        }
    }

    func text(_ value: String) -> String {
        let preferred = Locale.preferredLanguages.first ?? "en"
        let chinese = self == .chinese || (self == .system && preferred.hasPrefix("zh"))
        let locale = chinese ? "zh-Hans" : "en"
        guard let path = Bundle.main.path(forResource: locale, ofType: "lproj"),
              let bundle = Bundle(path: path) else { return value }
        return bundle.localizedString(forKey: value, value: value, table: nil)
    }
}

@main
struct PhoneMicApp: App {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var phone = PhonePeripheral()
    @AppStorage("language") private var language: PhoneLanguage = .system

    var body: some Scene {
        WindowGroup {
            ScrollView {
                VStack(alignment: .leading, spacing: 22) {
                    HStack(spacing: 12) {
                        Image(systemName: "mic.fill")
                            .font(.system(size: 22, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 48, height: 48)
                            .background(.blue, in: RoundedRectangle(cornerRadius: 14))
                        VStack(alignment: .leading, spacing: 3) {
                            Text("PhoneMic").font(.title.bold())
                            Text(language.text("手机麦克风")).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Menu(language.text("语言")) {
                            Picker(language.text("语言"), selection: $language) {
                                ForEach(PhoneLanguage.allCases, id: \.self) { option in
                                    Text(option.title(in: language)).tag(option)
                                }
                            }
                        }
                        .buttonStyle(.bordered)
                    }
                    VStack(alignment: .leading, spacing: 16) {
                        Text(language.text(phone.connected ? (phone.paused ? "麦克风已暂停" : "麦克风已开启") : "连接电脑"))
                            .font(.title2.bold())
                        Text(language.text(phone.status)).foregroundStyle(.secondary)
                        if let code = phone.code {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(language.text("配对码")).font(.footnote.weight(.semibold)).foregroundStyle(.blue)
                                Text(code).font(.system(.largeTitle, design: .monospaced).weight(.semibold))
                                    .accessibilityLabel(language.text("配对码") + " " + code)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(14)
                            .background(.blue.opacity(0.09), in: RoundedRectangle(cornerRadius: 13))
                        }
                        HStack {
                            if phone.connected {
                                Button(language.text(phone.paused ? "恢复麦克风" : "暂停麦克风")) { phone.toggleCapture() }
                                    .buttonStyle(.borderedProminent)
                            }
                            Button(language.text(phone.active ? "停止" : "开始广播")) {
                                if phone.active { phone.stop() }
                                else { phone.requestStart() }
                            }
                            .buttonStyle(.bordered)
                        }
                        .controlSize(.large)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(20)
                    .background(Color(uiColor: .secondarySystemGroupedBackground),
                                in: RoundedRectangle(cornerRadius: 20))
                    if phone.connected && phone.lenses > 0 {
                        VStack(alignment: .leading, spacing: 12) {
                            Text(language.text("摄像头")).font(.title3.bold())
                            Text(language.text(phone.cameraStatus)).foregroundStyle(.secondary)
                            HStack {
                                Button(language.text(phone.cameraActive ? "关闭摄像头" : "开启摄像头")) {
                                    if phone.cameraActive { phone.closeCamera() }
                                    else { phone.openCamera() }
                                }
                                if phone.cameraActive && phone.lenses == 3 {
                                    Button(language.text(phone.frontCamera ? "切到后置" : "切到前置")) {
                                        _ = phone.selectCamera(front: !phone.frontCamera)
                                    }
                                    .disabled(phone.cameraSwitching)
                                }
                            }
                            .buttonStyle(.bordered)
                            .controlSize(.large)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(20)
                        .background(Color(uiColor: .secondarySystemGroupedBackground),
                                    in: RoundedRectangle(cornerRadius: 20))
                    }
                }
                .frame(maxWidth: 530, alignment: .leading)
                .padding(24)
            }
            .frame(maxWidth: .infinity)
            .background(Color(uiColor: .systemGroupedBackground).ignoresSafeArea())
            .onChange(of: scenePhase) { phase in
                if phase == .background { phone.closeCamera() }
            }
            .onReceive(NotificationCenter.default.publisher(for: UIDevice.orientationDidChangeNotification)) { _ in
                phone.updateCameraOrientation()
            }
        }
    }
}

private struct Startup {
    let payload: Int
    let rate: Int
    let paused: Bool

    init?(_ value: String, maximum: Int) {
        guard value.hasPrefix("START:"), value.utf8.count <= 17, maximum >= 20 else { return nil }
        let fields = value.dropFirst(6).split(separator: ":", omittingEmptySubsequences: false)
        guard fields.count == 3, let payload = Int(fields[0]), (20...maximum).contains(payload),
              let rate = Int(fields[1]), (BleCodec.minRate...BleCodec.captureRate).contains(rate),
              fields[2] == "L" || fields[2] == "P" else { return nil }
        self.payload = payload
        self.rate = rate
        paused = fields[2] == "P"
    }
}

private struct MediaSettings {
    let rate: Int
    let liveVideo: Int
    let pausedVideo: Int

    init?(_ value: String) {
        guard value.hasPrefix("FMT:"), value.utf8.count <= 19 else { return nil }
        let fields = value.dropFirst(4).split(separator: ":", omittingEmptySubsequences: false)
        guard fields.count == 3, let rate = Int(fields[0]), (BleCodec.minRate...BleCodec.captureRate).contains(rate),
              let live = Int(fields[1]), let paused = Int(fields[2]),
              0 <= live, live <= paused, paused <= 8000 else { return nil }
        self.rate = rate
        liveVideo = live
        pausedVideo = paused
    }
}

final class PhonePeripheral: NSObject, ObservableObject, CBPeripheralManagerDelegate {
    private let serviceID = CBUUID(string: "a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45e")
    private let audioID = CBUUID(string: "a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45f")
    private let controlID = CBUUID(string: "a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb460")
    private let probeHeader: [UInt8] = [0x50, 0x4d, 0x35, 0x21, 0xff, 1]
    private let testHeader: [UInt8] = [0x50, 0x4d, 0x35, 0x3f, 0xff]
    private var bluetooth: CBPeripheralManager?
    private var audio: CBMutableCharacteristic?
    private var subscriberIDs = Set<UUID>()
    private var client: CBCentral?
    private var probeAttempt: UUID?
    private var lease: UUID?
    private var lastContact = 0.0
    private var audioInterrupted = false
    private var payload = 0
    private var capture: MicCapture?
    private var audioRate = 0
    private var captureState: Data?
    private var pending = [Data]()
    private var testPacket = Data()
    private var testRemaining = 0
    private var password = ""
    private var rejected = 0
    private var waitingForBluetooth = false
    private var camera: PhoneCamera?
    private var cameraID: UUID?
    private var lan: LanVideoClient?
    private var lanID: UUID?
    private var wifiAvailable = false
    private var videoKey: Data?
    private var videoAddresses = [(String, UInt16)]()
    private var prefersBluetooth = false
    private var liveBudget = 0
    private var pausedBudget = 0
    private var videoState: Data?
    private var videoPicture: Data?
    private var videoOffset = 0
    private var videoID: UInt16 = 0
    private var nextFragment = 0.0
    private var fragmentScheduled = false
    @Published private(set) var active = false
    @Published private(set) var connected = false
    @Published private(set) var paused = false
    @Published private(set) var code: String?
    @Published private(set) var status = "点「开始广播」，再在电脑端输入配对码。"
    let lenses = PhoneCamera.lenses
    @Published private(set) var cameraActive = false
    @Published private(set) var cameraSwitching = false
    @Published private(set) var frontCamera = true
    @Published private(set) var cameraStatus = "在电脑端查看手机画面。"

    override init() {
        super.init()
        NotificationCenter.default.addObserver(self, selector: #selector(audioInterruption(_:)),
                                               name: AVAudioSession.interruptionNotification, object: nil)
    }

    @objc private func audioInterruption(_ notice: Notification) {
        let value = (notice.userInfo?[AVAudioSessionInterruptionTypeKey] as? NSNumber)?.uintValue
        guard let type = value.flatMap(AVAudioSession.InterruptionType.init(rawValue:)) else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.audioInterrupted = type == .began
            if type == .began {
                self.capture?.stop(deactivate: false)
                self.capture = nil
                self.pending.removeAll(keepingCapacity: true)
            } else {
                self.recoverCapture()
            }
        }
    }

    func requestStart() {
        AVAudioSession.sharedInstance().requestRecordPermission { [weak self] allowed in
            DispatchQueue.main.async {
                guard let self = self else { return }
                guard allowed else {
                    self.status = "请在系统设置中允许麦克风权限。"
                    return
                }
                guard !self.active else { return }
                self.waitingForBluetooth = true
                if let bluetooth = self.bluetooth {
                    self.peripheralManagerDidUpdateState(bluetooth)
                } else {
                    self.status = "等待系统蓝牙授权…"
                    self.bluetooth = CBPeripheralManager(delegate: self, queue: .main)
                }
            }
        }
    }

    func peripheralManagerDidUpdateState(_ peripheral: CBPeripheralManager) {
        if peripheral.state == .poweredOn && waitingForBluetooth {
            waitingForBluetooth = false
            active = true
            rejected = 0
            password = String(format: "%06d", Int.random(in: 0...999999))
            let characteristic = CBMutableCharacteristic(type: audioID,
                properties: [.notify, .notifyEncryptionRequired], value: nil, permissions: [])
            audio = characteristic
            let command = CBMutableCharacteristic(type: controlID, properties: .write,
                value: nil, permissions: .writeEncryptionRequired)
            let service = CBMutableService(type: serviceID, primary: true)
            service.characteristics = [characteristic, command]
            peripheral.add(service)
        } else if peripheral.state == .unauthorized || peripheral.state == .poweredOff || peripheral.state == .unsupported {
            stop("请打开蓝牙，并允许 PhoneMic 使用蓝牙。")
        }
    }

    func peripheralManager(_ peripheral: CBPeripheralManager, didAdd service: CBService, error: Error?) {
        guard active, service.uuid == serviceID else { return }
        if let error = error {
            NSLog("PhoneMic Bluetooth service: %@", error.localizedDescription)
            stop("无法发布蓝牙服务。")
            return
        }
        peripheral.startAdvertising([CBAdvertisementDataServiceUUIDsKey: [serviceID],
                                     CBAdvertisementDataLocalNameKey: "PhoneMic iPhone"])
    }

    func peripheralManagerDidStartAdvertising(_ peripheral: CBPeripheralManager, error: Error?) {
        guard active else { return }
        if let error = error {
            NSLog("PhoneMic Bluetooth advertising: %@", error.localizedDescription)
            stop("无法广播。")
        }
        else { showCode() }
    }

    func peripheralManager(_ peripheral: CBPeripheralManager, central: CBCentral,
                           didSubscribeTo characteristic: CBCharacteristic) {
        if characteristic.uuid == audioID { subscriberIDs.insert(central.identifier) }
    }

    func peripheralManager(_ peripheral: CBPeripheralManager, central: CBCentral,
                           didUnsubscribeFrom characteristic: CBCharacteristic) {
        subscriberIDs.remove(central.identifier)
        if characteristic.uuid == audioID && client?.identifier == central.identifier { finishClient() }
    }

    func peripheralManager(_ peripheral: CBPeripheralManager, didReceiveWrite requests: [CBATTRequest]) {
        guard requests.count == 1, let request = requests.first else {
            if let first = requests.first { peripheral.respond(to: first, withResult: .requestNotSupported) }
            return
        }
        guard active, request.offset == 0, request.characteristic.uuid == controlID,
              let bytes = request.value else {
            peripheral.respond(to: request, withResult: .writeNotPermitted)
            return
        }
        let value = String(decoding: bytes, as: UTF8.self)
        let fromClient = client?.identifier == request.central.identifier
        if fromClient { lastContact = ProcessInfo.processInfo.systemUptime }
        let settings = fromClient ? MediaSettings(value) : nil
        if value == "STOP", fromClient {
            peripheral.respond(to: request, withResult: .success)
            finishClient()
        } else if connected, fromClient,
                  ["PAUSE", "RESUME", "PING"].contains(value) {
            let success = value == "PING" || setPaused(value == "PAUSE")
            if value == "PING" {
                recoverCapture()
                if captureState == nil { sendCaptureState() }
            }
            peripheral.respond(to: request, withResult: success ? .success : .unlikelyError)
        } else if connected, let settings = settings {
            applySettings(settings)
            peripheral.respond(to: request, withResult: .success)
        } else if connected, fromClient, value == "MEASURE", capture != nil, testRemaining == 0 {
            testPacket = Data(testHeader) + Data(count: payload - testHeader.count)
            testRemaining = 8
            peripheral.respond(to: request, withResult: .success)
            flush()
        } else if connected, fromClient, value.hasPrefix("V") {
            peripheral.respond(to: request, withResult: videoCommand(bytes, value: value) ? .success : .unlikelyError)
        } else if (client == nil || fromClient), subscriberIDs.contains(request.central.identifier), value == "PM5:" + password {
            let maximum = min(512, request.central.maximumUpdateValueLength)
            guard maximum >= 20 else {
                peripheral.respond(to: request, withResult: .invalidAttributeValueLength)
                return
            }
            if fromClient { finishClient() }
            client = request.central
            lastContact = ProcessInfo.processInfo.systemUptime
            armCalibrationTimeout()
            var probe = Data(probeHeader)
            probe.append(Data(count: maximum - probeHeader.count))
            pending.append(probe)
            peripheral.respond(to: request, withResult: .success)
            flush()
            status = "已验证配对码，正在测量蓝牙音频包大小…"
        } else if fromClient, probeAttempt != nil, payload == 0,
                  let startup = Startup(value, maximum: min(512, request.central.maximumUpdateValueLength)) {
            do {
                payload = startup.payload
                audioRate = startup.rate
                pending.removeAll(keepingCapacity: true)
                if startup.paused {
                    connected = true
                    paused = true
                    code = nil
                    status = "麦克风已暂停，连接保持。"
                    sendCaptureState()
                } else {
                    try startCapture(maximumValue: payload)
                }
                probeAttempt = nil
                let token = UUID()
                lease = token
                checkContact(token)
                peripheral.respond(to: request, withResult: .success)
            } catch {
                peripheral.respond(to: request, withResult: .unlikelyError)
                NSLog("PhoneMic microphone: %@", error.localizedDescription)
                finishClient()
                status = "无法启动麦克风。"
            }
        } else if fromClient, probeAttempt != nil,
                  payload == 0, value.hasPrefix("TEST:"), let size = Int(value.dropFirst(5)),
                  (20...min(512, request.central.maximumUpdateValueLength)).contains(size) {
            payload = size
            armCalibrationTimeout()
            var test = Data(testHeader)
            test.append(Data(count: size - testHeader.count))
            pending.append(contentsOf: Array(repeating: test, count: 13))
            peripheral.respond(to: request, withResult: .success)
            flush()
            status = "正在测量蓝牙传输速度…"
        } else if probeAttempt != nil, payload > 0, let settings = settings {
            do {
                pending.removeAll(keepingCapacity: true)
                applySettings(settings)
                try startCapture(maximumValue: payload)
                probeAttempt = nil
                peripheral.respond(to: request, withResult: .success)
            } catch {
                peripheral.respond(to: request, withResult: .unlikelyError)
                NSLog("PhoneMic microphone: %@", error.localizedDescription)
                stop("无法启动麦克风。")
            }
        } else {
            peripheral.respond(to: request, withResult: .insufficientAuthorization)
            if client == nil && subscriberIDs.contains(request.central.identifier) {
                rejected += 1
                if rejected >= 5 { stop("配对码输入过多。请重新广播。") }
            }
        }
    }

    private func armCalibrationTimeout() {
        let attempt = UUID()
        probeAttempt = attempt
        DispatchQueue.main.asyncAfter(deadline: .now() + 12) { [weak self] in
            guard let self = self, self.probeAttempt == attempt else { return }
            self.finishClient()
        }
    }

    private func checkContact(_ token: UUID) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 10) { [weak self] in
            guard let self = self, self.lease == token else { return }
            if ProcessInfo.processInfo.systemUptime - self.lastContact < 45 {
                self.checkContact(token)
            } else {
                self.finishClient()
            }
        }
    }

    private func recoverCapture() {
        guard connected, !paused, !audioInterrupted, capture == nil else { return }
        try? startCapture(maximumValue: payload, recovering: true)
    }

    private func startCapture(maximumValue: Int, recovering: Bool = false) throws {
        let generation = UUID()
        let created = try MicCapture(maximumValue: maximumValue, rate: audioRate, generation: generation) { [weak self] packet in
            DispatchQueue.main.async {
                guard let self = self, self.capture?.generation == generation else { return }
                if self.pending.count >= 4 { self.pending.removeFirst() }
                self.pending.append(packet)
                self.flush()
            }
        }
        capture = created
        connected = true
        paused = false
        code = nil
        status = "已连接，正在向电脑发送麦克风音频。"
        if recovering {
            captureState = Data("PM5RESET".utf8)
            flush()
        } else {
            sendCaptureState()
        }
        updateVideoRoute()
    }

    private func applySettings(_ settings: MediaSettings) {
        audioRate = settings.rate
        capture?.selectRate(settings.rate)
        liveBudget = settings.liveVideo
        pausedBudget = settings.pausedVideo
        if videoBudget == 0 { videoPicture = nil }
        updateVideoRoute()
    }

    func toggleCapture() { _ = setPaused(!paused) }

    private func setPaused(_ requested: Bool) -> Bool {
        if requested == paused {
            sendCaptureState()
            return true
        }
        pending.removeAll(keepingCapacity: true)
        testRemaining = 0
        if requested {
            capture?.stop()
            capture = nil
            paused = true
            status = "麦克风已暂停，连接保持。"
            sendCaptureState()
            updateVideoRoute()
            return true
        }
        do {
            try startCapture(maximumValue: payload)
            return true
        } catch {
            status = "无法恢复麦克风。请检查系统麦克风权限。"
            return false
        }
    }

    private func sendCaptureState() {
        captureState = Data((paused ? "PM5PAUSE" : "PM5LIVE").utf8)
        flush()
    }

    func peripheralManagerIsReady(toUpdateSubscribers peripheral: CBPeripheralManager) { flush() }

    private func flush() {
        guard let bluetooth = bluetooth, let audio = audio, let client = client else { return }
        if let marker = captureState {
            guard bluetooth.updateValue(marker, for: audio, onSubscribedCentrals: [client]) else { return }
            captureState = nil
        }
        if let marker = videoState {
            guard bluetooth.updateValue(marker, for: audio, onSubscribedCentrals: [client]) else { return }
            videoState = nil
        }
        while let packet = pending.first {
            guard bluetooth.updateValue(packet, for: audio, onSubscribedCentrals: [client]) else { return }
            pending.removeFirst()
        }
        if testRemaining > 0 {
            if bluetooth.updateValue(testPacket, for: audio, onSubscribedCentrals: [client]) {
                testRemaining -= 1
            }
            return
        }
        sendVideoFragment(bluetooth, audio: audio, client: client)
    }

    func openCamera() {
        guard connected, lenses > 0, cameraID == nil else { return }
        let token = UUID()
        cameraID = token
        cameraStatus = "正在开启摄像头…"
        AVCaptureDevice.requestAccess(for: .video) { [weak self] allowed in
            DispatchQueue.main.async {
                guard let self = self, self.cameraID == token, self.connected,
                      UIApplication.shared.applicationState != .background else { return }
                guard allowed else {
                    self.cameraID = nil
                    self.cameraStatus = "请在系统设置中允许摄像头权限。"
                    return
                }
                self.startCamera(token)
            }
        }
    }

    private func startCamera(_ token: UUID) {
        let front = self.frontCamera && lenses & 1 != 0 || lenses & 2 == 0
        let created = PhoneCamera(deliver: { [weak self] picture, route in
            guard let self = self, self.cameraID == token, !self.cameraSwitching,
                  route == self.videoRoute else { return }
            switch route {
            case .wifi:
                self.lan?.frame(picture)
            case .bluetooth:
                self.videoPicture = picture
                self.videoOffset = 0
                self.videoID &+= 1
                self.updateVideoRoute()
                self.flush()
            case .waiting: break
            }
        }, ready: { [weak self] front in
            guard let self = self, self.cameraID == token else { return }
            self.frontCamera = front
            self.cameraSwitching = false
            self.cameraStatus = front ? "正在使用前置摄像头。" : "正在使用后置摄像头。"
            self.videoState = Data("PMV:\(front ? "F" : "R"):\(self.lenses)".utf8)
            self.flush()
        }, onError: { [weak self] in
            guard let self = self, self.cameraID == token else { return }
            self.closeCamera()
            self.cameraStatus = "无法开启摄像头。请检查摄像头是否被其他应用占用。"
        })
        camera = created
        cameraActive = true
        cameraSwitching = true
        UIDevice.current.beginGeneratingDeviceOrientationNotifications()
        updateCameraOrientation()
        updateVideoRoute()
        created.select(front: front)
    }

    func closeCamera() {
        cameraID = nil
        guard let previous = camera else { return }
        camera = nil
        cameraActive = false
        cameraSwitching = false
        cameraStatus = "在电脑端查看手机画面。"
        UIDevice.current.endGeneratingDeviceOrientationNotifications()
        previous.stop()
        clearPicture()
    }

    func selectCamera(front: Bool) -> Bool {
        guard let camera = camera, !cameraSwitching, lenses & (front ? 1 : 2) != 0 else {
            return false
        }
        if front == frontCamera { return true }
        cameraSwitching = true
        cameraStatus = "正在切换镜头…"
        clearPicture()
        camera.select(front: front)
        return true
    }

    func updateCameraOrientation() {
        guard let camera = camera else { return }
        switch UIDevice.current.orientation {
        case .portrait: camera.setOrientation(.portrait)
        case .portraitUpsideDown: camera.setOrientation(.portraitUpsideDown)
        case .landscapeLeft: camera.setOrientation(.landscapeRight)
        case .landscapeRight: camera.setOrientation(.landscapeLeft)
        default: break
        }
    }

    private var videoBudget: Int { paused ? pausedBudget : liveBudget }

    private var videoRoute: VideoRoute {
        if wifiAvailable && (!prefersBluetooth || videoBudget == 0) { return .wifi }
        return videoBudget > 0 && videoPicture == nil ? .bluetooth(videoBudget) : .waiting
    }

    private func updateVideoRoute() {
        if videoRoute == .wifi { videoPicture = nil }
        camera?.setRoute(videoRoute)
    }

    private func clearPicture() {
        videoPicture = nil
        nextFragment = 0
        lan?.clear()
        videoState = Data("PMVOFF".utf8)
        flush()
        updateVideoRoute()
    }

    private func closeLan() {
        lanID = nil
        lan?.close()
        lan = nil
        wifiAvailable = false
        updateVideoRoute()
    }

    private func videoCommand(_ bytes: Data, value: String) -> Bool {
        if bytes.count == 20 && value.hasPrefix("VKEY") {
            closeLan()
            videoKey = Data(bytes.dropFirst(4))
            videoAddresses.removeAll(keepingCapacity: true)
            return true
        }
        if bytes.count == 10 && value.hasPrefix("VNET") {
            guard videoKey != nil, videoAddresses.count < 8 else { return false }
            let octets = Array(bytes.dropFirst(4).prefix(4))
            let port = bytes.suffix(2).reduce(0 as UInt16) { ($0 << 8) | UInt16($1) }
            let local = octets[0] == 10 || octets.starts(with: [192, 168]) ||
                (octets[0] == 172 && (16...31).contains(octets[1])) || octets.starts(with: [169, 254])
            guard local, port > 0 else { return false }
            videoAddresses.append((octets.map { String($0) }.joined(separator: "."), port))
            return true
        }
        if value == "VDIAL" {
            guard let key = videoKey, !videoAddresses.isEmpty else { return false }
            closeLan()
            let token = UUID()
            lanID = token
            lan = LanVideoClient(secret: key, addresses: videoAddresses) { [weak self] ready in
                guard let self = self, self.lanID == token else { return }
                self.wifiAvailable = ready
                self.updateVideoRoute()
            }
            return true
        }
        switch value {
        case "VLENS:F": return selectCamera(front: true)
        case "VLENS:R": return selectCamera(front: false)
        case "VSEL:A", "VSEL:W", "VSEL:B":
            prefersBluetooth = value == "VSEL:B"
            videoPicture = nil
            nextFragment = 0
            lan?.clear()
            updateVideoRoute()
            return true
        default: return false
        }
    }

    private func sendVideoFragment(_ bluetooth: CBPeripheralManager, audio: CBMutableCharacteristic,
                                   client: CBCentral) {
        guard let picture = videoPicture, !picture.isEmpty, picture.count <= PhoneCamera.maxBluetoothFrameBytes,
              videoBudget > 0, payload > 11 else { return }
        let remaining = nextFragment - ProcessInfo.processInfo.systemUptime
        if remaining > 0 {
            if !fragmentScheduled {
                fragmentScheduled = true
                DispatchQueue.main.asyncAfter(deadline: .now() + remaining) { [weak self] in
                    self?.fragmentScheduled = false
                    self?.flush()
                }
            }
            return
        }
        let end = min(picture.count, videoOffset + payload - 11)
        var packet = Data([0x50, 0x4d, 0x56, 0x21, 0xff])
        for number in [videoID, UInt16(videoOffset), UInt16(picture.count)] {
            packet.append(UInt8(truncatingIfNeeded: number))
            packet.append(UInt8(number >> 8))
        }
        packet.append(picture[videoOffset..<end])
        guard bluetooth.updateValue(packet, for: audio, onSubscribedCentrals: [client]) else { return }
        videoOffset = end
        nextFragment = ProcessInfo.processInfo.systemUptime + Double(packet.count) / Double(videoBudget)
        if end == picture.count {
            videoPicture = nil
            updateVideoRoute()
        } else {
            sendVideoFragment(bluetooth, audio: audio, client: client)
        }
    }

    private func showCode() {
        if !active { return }
        code = password
        status = "在电脑端搜索手机并输入配对码。"
    }

    private func finishClient() {
        capture?.stop()
        capture = nil
        client = nil
        closeCamera()
        closeLan()
        videoKey = nil
        videoAddresses.removeAll()
        liveBudget = 0
        pausedBudget = 0
        prefersBluetooth = false
        videoState = nil
        probeAttempt = nil
        lease = nil
        payload = 0
        connected = false
        paused = false
        captureState = nil
        testRemaining = 0
        pending.removeAll(keepingCapacity: true)
        showCode()
    }

    func stop(_ message: String = "广播已停止。") {
        waitingForBluetooth = false
        active = false
        finishClient()
        bluetooth?.stopAdvertising()
        bluetooth?.removeAllServices()
        subscriberIDs.removeAll()
        audio = nil
        password = ""
        code = nil
        status = message
    }
}

private final class MicCapture {
    let generation: UUID
    private let engine = AVAudioEngine()
    private let rateLock = NSLock()
    private var rate: Int
    private var tapInstalled = false

    init(maximumValue: Int, rate: Int, generation: UUID, send: @escaping (Data) -> Void) throws {
        self.generation = generation
        self.rate = rate
        let sampleRate = Double(BleCodec.captureRate)
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playAndRecord, mode: .default, options: [.mixWithOthers])
        try session.setActive(true)
        do {
            let input = engine.inputNode
            let nativeFormat = input.outputFormat(forBus: 0)
            guard let output = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: sampleRate, channels: 1,
                                             interleaved: false),
                  nativeFormat.channelCount > 0, nativeFormat.sampleRate > 0,
                  let converter = AVAudioConverter(from: nativeFormat, to: output) else {
                throw NSError(domain: "PhoneMic", code: 1, userInfo: [NSLocalizedDescriptionKey: "麦克风格式不受支持"])
            }
            var encoder = BleCodec(maximum: maximumValue, rate: rate)
            input.installTap(onBus: 0, bufferSize: 1024, format: nativeFormat) { [weak self] buffer, _ in
                guard let self = self else { return }
                let capacity = AVAudioFrameCount(ceil(Double(buffer.frameLength) * sampleRate / nativeFormat.sampleRate)) + 16
                guard let pcm = AVAudioPCMBuffer(pcmFormat: output, frameCapacity: capacity) else { return }
                var consumed = false
                let result = converter.convert(to: pcm, error: nil) { _, status in
                    if consumed {
                        status.pointee = .noDataNow
                        return nil
                    }
                    consumed = true
                    status.pointee = .haveData
                    return buffer
                }
                guard result != .error, pcm.frameLength > 0, let channel = pcm.int16ChannelData?.pointee else { return }
                let rate = self.selectedRate()
                for sample in UnsafeBufferPointer(start: channel, count: Int(pcm.frameLength)) {
                    if let packet = encoder.push(sample, rate: rate) { send(packet) }
                }
            }
            tapInstalled = true
            try engine.start()
        } catch {
            stop()
            throw error
        }
    }

    func selectRate(_ rate: Int) {
        rateLock.lock()
        self.rate = rate
        rateLock.unlock()
    }

    private func selectedRate() -> Int {
        rateLock.lock()
        defer { rateLock.unlock() }
        return rate
    }

    func stop(deactivate: Bool = true) {
        engine.stop()
        if tapInstalled {
            engine.inputNode.removeTap(onBus: 0)
            tapInstalled = false
        }
        if deactivate { try? AVAudioSession.sharedInstance().setActive(false) }
    }
}
