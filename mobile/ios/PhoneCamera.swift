import AVFoundation
import CoreImage
import CryptoKit
import Foundation
import ImageIO
import Network

enum VideoRoute: Equatable {
    case waiting
    case wifi
    case bluetooth(Int)
}

final class PhoneCamera: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    static let maxBluetoothFrameBytes = 32 * 1024

    private let queue = DispatchQueue(label: "PhoneMic.camera")
    private let encoder = CIContext()
    private let colorSpace = CGColorSpaceCreateDeviceRGB()
    private let deliver: (Data, VideoRoute) -> Void
    private let ready: (Bool) -> Void
    private let onError: () -> Void
    private var session: AVCaptureSession?
    private var output: AVCaptureVideoDataOutput?
    private var stopped = false
    private var route: VideoRoute = .waiting
    private var orientation = AVCaptureVideoOrientation.portrait
    private var nextFrame = 0.0

    static var lenses: UInt8 {
        let front: UInt8 = device(front: true) == nil ? 0 : 1
        return front | (device(front: false) == nil ? 0 : 2)
    }

    private static func device(front: Bool) -> AVCaptureDevice? {
        AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: front ? .front : .back)
    }

    init(deliver: @escaping (Data, VideoRoute) -> Void, ready: @escaping (Bool) -> Void,
         onError: @escaping () -> Void) {
        self.deliver = deliver
        self.ready = ready
        self.onError = onError
    }

    func select(front: Bool) {
        queue.async {
            guard !self.stopped else { return }
            self.session?.stopRunning()
            self.session = nil
            self.output = nil
            let session = AVCaptureSession()
            if session.canSetSessionPreset(.hd1920x1080) { session.sessionPreset = .hd1920x1080 }
            else if session.canSetSessionPreset(.hd1280x720) { session.sessionPreset = .hd1280x720 }
            else if session.canSetSessionPreset(.vga640x480) { session.sessionPreset = .vga640x480 }
            #if os(iOS)
            session.automaticallyConfiguresApplicationAudioSession = false
            #endif
            guard let camera = Self.device(front: front), let input = try? AVCaptureDeviceInput(device: camera),
                  session.canAddInput(input) else {
                DispatchQueue.main.async(execute: self.onError)
                return
            }
            let output = AVCaptureVideoDataOutput()
            output.alwaysDiscardsLateVideoFrames = true
            output.setSampleBufferDelegate(self, queue: self.queue)
            guard session.canAddOutput(output) else {
                DispatchQueue.main.async(execute: self.onError)
                return
            }
            session.addInput(input)
            session.addOutput(output)
            self.output = output
            self.session = session
            self.applyOrientation()
            self.nextFrame = 0
            session.startRunning()
            DispatchQueue.main.async(execute: session.isRunning ? { self.ready(front) } : self.onError)
        }
    }

    func setRoute(_ route: VideoRoute) {
        queue.async {
            if self.route != route {
                self.nextFrame = 0
                self.route = route
            }
        }
    }

    func setOrientation(_ orientation: AVCaptureVideoOrientation) {
        queue.async {
            self.orientation = orientation
            self.applyOrientation()
        }
    }

    private func applyOrientation() {
        if let connection = output?.connection(with: .video), connection.isVideoOrientationSupported {
            connection.videoOrientation = orientation
        }
    }

    func stop() {
        queue.async {
            self.stopped = true
            self.session?.stopRunning()
            self.session = nil
            self.output = nil
        }
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput buffer: CMSampleBuffer,
                       from connection: AVCaptureConnection) {
        let now = ProcessInfo.processInfo.systemUptime
        let route = self.route
        let interval = route == .wifi ? 1.0 / 24.0 : 0.5
        guard !stopped, output === self.output, route != .waiting, now >= nextFrame,
              let pixels = CMSampleBufferGetImageBuffer(buffer) else { return }
        nextFrame = now - nextFrame > interval ? now + interval : nextFrame + interval
        let image = CIImage(cvPixelBuffer: pixels)
        let picture: Data?
        switch route {
        case .waiting: return
        case .wifi:
            picture = jpeg(resize(image, width: 1280, height: 720),
                           qualities: [0.80, 0.65], limit: LanVideoClient.maxFrameBytes)
        case .bluetooth(let budget):
            let limit = min(Self.maxBluetoothFrameBytes, budget * 6)
            picture = jpeg(resize(image, width: 640, height: 360),
                           qualities: [0.55, 0.35, 0.22, 0.12], limit: limit)
        }
        if let picture = picture {
            DispatchQueue.main.async { self.deliver(picture, route) }
        }
    }

    private func resize(_ image: CIImage, width: CGFloat, height: CGFloat) -> CIImage {
        let extent = image.extent
        let factor = min(extent.width / width, extent.height / height)
        let crop = CGRect(x: extent.midX - width * factor / 2, y: extent.midY - height * factor / 2,
                          width: width * factor, height: height * factor)
        return image.cropped(to: crop)
            .transformed(by: CGAffineTransform(translationX: -crop.minX, y: -crop.minY))
            .transformed(by: CGAffineTransform(scaleX: 1 / factor, y: 1 / factor))
            .cropped(to: CGRect(x: 0, y: 0, width: width, height: height))
    }

    private func jpeg(_ image: CIImage, qualities: [Double], limit: Int) -> Data? {
        let option = CIImageRepresentationOption(rawValue: kCGImageDestinationLossyCompressionQuality as String)
        for quality in qualities {
            if let picture = encoder.jpegRepresentation(of: image, colorSpace: colorSpace, options: [option: quality]),
               picture.count <= limit {
                return picture
            }
        }
        return nil
    }
}

final class LanVideoClient {
    static let maxFrameBytes = 512 * 1024

    private let queue = DispatchQueue(label: "PhoneMic.video")
    private let secret: SymmetricKey
    private let addresses: [(String, UInt16)]
    private let state: (Bool) -> Void
    private var connection: NWConnection?
    private var prefix = Data()
    private var closed = false
    private var ready = false
    private var reading = false
    private var waiting = false
    private var clearPending = false
    private var next: Data?
    private var sequence: UInt32 = 1
    private var lastSend = 0.0
    private var attempt = 0

    init(secret: Data, addresses: [(String, UInt16)], state: @escaping (Bool) -> Void) {
        self.secret = SymmetricKey(data: secret)
        self.addresses = addresses
        self.state = state
        queue.async { self.dial() }
    }

    func frame(_ jpeg: Data) {
        guard jpeg.count <= Self.maxFrameBytes else { return }
        queue.async {
            guard self.ready, let socket = self.connection else { return }
            self.next = Data([1]) + jpeg
            self.pump(socket)
        }
    }

    func clear() {
        queue.async {
            self.next = nil
            guard self.ready, let socket = self.connection else { return }
            self.clearPending = true
            self.pump(socket)
        }
    }

    func close() {
        queue.async {
            self.closed = true
            self.connection?.cancel()
            self.connection = nil
        }
    }

    private func dial() {
        guard !closed, !addresses.isEmpty else { return }
        let (host, number) = addresses[attempt % addresses.count]
        guard let port = NWEndpoint.Port(rawValue: number) else { return }
        attempt += 1
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        let socket = NWConnection(host: NWEndpoint.Host(host), port: port,
                                  using: NWParameters(tls: nil, tcp: tcp))
        connection = socket
        socket.stateUpdateHandler = { [weak self, weak socket] phase in
            guard let self = self, let socket = socket, self.connection === socket else { return }
            switch phase {
            case .ready: self.hello(socket)
            case .failed, .cancelled: self.disconnected(socket)
            default: break
            }
        }
        socket.start(queue: queue)
        queue.asyncAfter(deadline: .now() + 2) { [weak self, weak socket] in
            if let self = self, let socket = socket, self.connection === socket, !self.ready {
                self.disconnected(socket)
            }
        }
    }

    private func hello(_ socket: NWConnection) {
        var random = SystemRandomNumberGenerator()
        prefix = Data((0..<8).map { _ in UInt8.random(in: 0...255, using: &random) })
        guard let hello = seal(Data([0]), sequence: 0) else { disconnected(socket); return }
        socket.send(content: Data("PMV1".utf8) + prefix + hello, completion: .contentProcessed { [weak self, weak socket] error in
            guard let self = self, let socket = socket, self.connection === socket else { return }
            if error != nil { self.disconnected(socket); return }
            self.ack(socket, sequence: .max) {
                self.ready = true
                self.sequence = 1
                DispatchQueue.main.async { self.state(true) }
                self.pump(socket)
            }
        })
    }

    private func pump(_ socket: NWConnection) {
        guard connection === socket, ready, !closed, !reading else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if next == nil && !clearPending && now - lastSend < 1 {
            if !waiting {
                waiting = true
                queue.asyncAfter(deadline: .now() + 1 - (now - lastSend)) { [weak self, weak socket] in
                    guard let self = self, let socket = socket, self.connection === socket else { return }
                    self.waiting = false
                    self.pump(socket)
                }
            }
            return
        }
        let record = clearPending ? Data([2]) : (next ?? Data([0]))
        guard sequence < UInt32(Int32.max), let data = seal(record, sequence: sequence) else {
            disconnected(socket)
            return
        }
        let expected = sequence | 0x8000_0000
        if clearPending { clearPending = false }
        else { next = nil }
        reading = true
        lastSend = now
        socket.send(content: data, completion: .contentProcessed { [weak self, weak socket] error in
            guard let self = self, let socket = socket, self.connection === socket else { return }
            if error != nil { self.disconnected(socket); return }
            self.ack(socket, sequence: expected) {
                self.reading = false
                self.sequence += 1
                self.pump(socket)
            }
        })
        queue.asyncAfter(deadline: .now() + 2.5) { [weak self, weak socket] in
            guard let self = self, let socket = socket, self.connection === socket else { return }
            if self.reading && self.sequence | 0x8000_0000 == expected { self.disconnected(socket) }
        }
    }

    private func ack(_ socket: NWConnection, sequence: UInt32, success: @escaping () -> Void) {
        socket.receive(minimumIncompleteLength: 21, maximumLength: 21) { [weak self, weak socket] bytes, _, _, _ in
            guard let self = self, let socket = socket, self.connection === socket else { return }
            guard let bytes = bytes, bytes.count == 21, bytes.prefix(4) == Data([0, 0, 0, 17]),
                  let nonce = try? AES.GCM.Nonce(data: self.nonce(sequence)),
                  let box = try? AES.GCM.SealedBox(nonce: nonce, ciphertext: bytes.dropFirst(4).prefix(1),
                                                   tag: bytes.suffix(16)),
                  let clear = try? AES.GCM.open(box, using: self.secret), clear == Data([0]) else {
                self.disconnected(socket)
                return
            }
            success()
        }
    }

    private func seal(_ bytes: Data, sequence: UInt32) -> Data? {
        guard let nonce = try? AES.GCM.Nonce(data: nonce(sequence)),
              let box = try? AES.GCM.seal(bytes, using: secret, nonce: nonce) else { return nil }
        let record = box.ciphertext + box.tag
        return Self.bigEndian(UInt32(record.count)) + record
    }

    private func nonce(_ sequence: UInt32) -> Data {
        prefix + Self.bigEndian(sequence)
    }

    private static func bigEndian(_ value: UInt32) -> Data {
        var integer = value.bigEndian
        return withUnsafeBytes(of: &integer) { Data($0) }
    }

    private func disconnected(_ socket: NWConnection) {
        connection = nil
        socket.cancel()
        ready = false
        reading = false
        waiting = false
        clearPending = false
        next = nil
        DispatchQueue.main.async { self.state(false) }
        queue.asyncAfter(deadline: .now() + 0.6) { [weak self] in self?.dial() }
    }
}
