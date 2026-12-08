import AVFoundation
import CoreImage
import CryptoKit
import Foundation
import ImageIO
import Network
import zlib

enum VideoRoute: Equatable {
    case waiting
    case wifi
    case bluetooth(Int)
}

final class PhoneCamera: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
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
        let interval = route == .wifi ? 1.0 / 24.0 : 0.16
        guard !stopped, output === self.output, route != .waiting, now >= nextFrame,
              let pixels = CMSampleBufferGetImageBuffer(buffer) else { return }
        nextFrame = now - nextFrame > interval ? now + interval : nextFrame + interval
        let image = CIImage(cvPixelBuffer: pixels)
        let picture: Data?
        switch route {
        case .waiting: return
        case .wifi:
            let landscape = resize(image, width: 1280, height: 720)
            let quality = CIImageRepresentationOption(rawValue: kCGImageDestinationLossyCompressionQuality as String)
            let sharp = encoder.jpegRepresentation(of: landscape, colorSpace: colorSpace, options: [quality: 0.80])
            if let sharp = sharp, sharp.count <= 512 * 1024 {
                picture = sharp
            } else {
                picture = encoder.jpegRepresentation(of: landscape, colorSpace: colorSpace, options: [quality: 0.65])
            }
        case .bluetooth(let budget):
            let width = budget >= 3400 ? 128 : budget >= 1700 ? 96 : budget >= 700 ? 64 : budget >= 350 ? 48 : 32
            picture = radio(image, width: width, height: width * 9 / 16)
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

    private func radio(_ image: CIImage, width: Int, height: Int) -> Data? {
        let landscape = resize(image, width: CGFloat(width), height: CGFloat(height))
        var rgba = [UInt8](repeating: 0, count: width * height * 4)
        rgba.withUnsafeMutableBytes { bytes in
            if let address = bytes.baseAddress {
                encoder.render(landscape, toBitmap: address, rowBytes: width * 4, bounds: landscape.extent,
                               format: .RGBA8, colorSpace: colorSpace)
            }
        }
        var packed = [UInt8]()
        packed.reserveCapacity(width * height / 2 + width / 4 * ((height + 3) / 4))
        for offset in stride(from: 0, to: rgba.count, by: 8) {
            let a = Self.luma(rgba, offset)
            let b = Self.luma(rgba, offset + 4)
            packed.append((a & 0xf0) | (b >> 4))
        }
        for y in stride(from: 0, to: height, by: 4) {
            for x in stride(from: 0, to: width, by: 4) {
                let offset = (min(y + 2, height - 1) * width + x + 2) * 4
                let r = Int(rgba[offset]), g = Int(rgba[offset + 1]), b = Int(rgba[offset + 2])
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128
                packed.append(UInt8((min(15, (u + 8) / 16) << 4) | min(15, (v + 8) / 16)))
            }
        }
        var length = compressBound(uLong(packed.count))
        var compressed = [UInt8](repeating: 0, count: Int(length))
        guard compress2(&compressed, &length, packed, uLong(packed.count), Z_BEST_SPEED) == Z_OK else {
            return nil
        }
        return Data("PMB2".utf8) + Data([UInt8(width), UInt8(height)]) + Data(compressed.prefix(Int(length)))
    }
    private static func luma(_ rgba: [UInt8], _ offset: Int) -> UInt8 {
        let r = Int(rgba[offset]), g = Int(rgba[offset + 1]), b = Int(rgba[offset + 2])
        return UInt8(((66 * r + 129 * g + 25 * b + 128) >> 8) + 16)
    }

}

final class LanVideoClient {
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
        guard jpeg.count <= 512 * 1024 else { return }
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
