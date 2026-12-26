import AVFoundation
import SwiftUI
import UIKit

/// A permission failure must leave a way back to code entry even on devices without a camera.
public struct QRCodeScannerView: UIViewControllerRepresentable {
    public let onScanned: (String) -> Void
    public let onCancel: () -> Void
    private let cancelTitle: String
    private let hint: String
    private let unavailable: String

    public init(onScanned: @escaping (String) -> Void, onCancel: @escaping () -> Void,
                cancelTitle: String = "Cancel", hint: String = "Scan the QR code on your computer",
                unavailable: String = "Camera unavailable. Paste a code instead.") {
        self.onScanned = onScanned
        self.onCancel = onCancel
        self.cancelTitle = cancelTitle
        self.hint = hint
        self.unavailable = unavailable
    }

    public func makeUIViewController(context: Context) -> QRScannerViewController {
        let vc = QRScannerViewController()
        vc.onScanned = onScanned
        vc.onCancel = onCancel
        vc.cancelTitle = cancelTitle
        vc.hint = hint
        vc.unavailable = unavailable
        return vc
    }

    public func updateUIViewController(_ controller: QRScannerViewController, context: Context) {}
}

public final class QRScannerViewController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    public var onScanned: ((String) -> Void)?
    public var onCancel: (() -> Void)?
    fileprivate var cancelTitle = ""
    fileprivate var hint = ""
    fileprivate var unavailable = ""

    private let session = AVCaptureSession()
    private let captureQueue = DispatchQueue(label: "dev.nnremote.ios.qr")
    private let instructions = UILabel()
    private let guide = UIImageView(image: UIImage(systemName: "viewfinder"))
    private var preview: AVCaptureVideoPreviewLayer?
    private var didEmit = false
    private var active = false

    public override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        let close = UIButton(type: .system)
        close.configuration = .tinted()
        close.configuration?.cornerStyle = .capsule
        close.setTitle(cancelTitle, for: .normal)
        close.tintColor = .white
        close.addTarget(self, action: #selector(handleCancel), for: .touchUpInside)
        instructions.font = .preferredFont(forTextStyle: .body)
        instructions.adjustsFontForContentSizeCategory = true
        instructions.textColor = .white
        instructions.textAlignment = .center
        instructions.numberOfLines = 0
        instructions.text = hint
        instructions.layer.shadowOpacity = 0.8
        instructions.layer.shadowRadius = 4
        guide.preferredSymbolConfiguration = .init(weight: .ultraLight)
        guide.tintColor = .white
        guide.contentMode = .scaleAspectFit
        guide.isAccessibilityElement = false
        let safe = view.safeAreaLayoutGuide
        for item in [guide, instructions, close] {
            item.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(item)
        }
        close.accessibilityIdentifier = "cancel-scan"
        let idealCenter = guide.centerYAnchor.constraint(equalTo: safe.centerYAnchor, constant: -52)
        idealCenter.priority = .defaultHigh
        idealCenter.isActive = true
        let idealWidth = guide.widthAnchor.constraint(equalToConstant: 280)
        idealWidth.priority = .defaultLow
        idealWidth.isActive = true
        NSLayoutConstraint.activate([
            close.bottomAnchor.constraint(equalTo: safe.bottomAnchor, constant: -20),
            close.centerXAnchor.constraint(equalTo: safe.centerXAnchor),
            close.heightAnchor.constraint(greaterThanOrEqualToConstant: 48),
            close.widthAnchor.constraint(greaterThanOrEqualToConstant: 120),
            instructions.leadingAnchor.constraint(equalTo: safe.leadingAnchor, constant: 24),
            instructions.trailingAnchor.constraint(equalTo: safe.trailingAnchor, constant: -24),
            instructions.bottomAnchor.constraint(equalTo: close.topAnchor, constant: -22),
            guide.widthAnchor.constraint(lessThanOrEqualTo: safe.widthAnchor, multiplier: 0.78),
            guide.heightAnchor.constraint(equalTo: guide.widthAnchor),
            guide.centerXAnchor.constraint(equalTo: safe.centerXAnchor),
            guide.topAnchor.constraint(greaterThanOrEqualTo: safe.topAnchor),
            guide.bottomAnchor.constraint(lessThanOrEqualTo: instructions.topAnchor, constant: -12)
        ])
    }

    public override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        active = true
        guard AVCaptureDevice.default(for: .video) != nil else { showUnavailable(); return }
        AVCaptureDevice.requestAccess(for: .video) { [weak self] allowed in
            DispatchQueue.main.async {
                guard let self, self.active else { return }
                if allowed { self.start() } else { self.showUnavailable() }
            }
        }
    }

    private func showUnavailable() {
        instructions.text = unavailable
        guide.image = UIImage(systemName: "camera.fill.badge.ellipsis")
        guide.tintColor = .lightGray
    }

    private func start() {
        if preview == nil {
            guard let device = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: device),
                  session.canAddInput(input) else { showUnavailable(); return }
            session.addInput(input)
            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else { showUnavailable(); return }
            session.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: .main)
            output.metadataObjectTypes = [.qr]
            let layer = AVCaptureVideoPreviewLayer(session: session)
            layer.frame = view.bounds
            layer.videoGravity = .resizeAspectFill
            view.layer.insertSublayer(layer, at: 0)
            preview = layer
        }
        captureQueue.async { [session] in session.startRunning() }
    }

    public override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        preview?.frame = view.bounds
    }

    public override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        active = false
        captureQueue.async { [session] in session.stopRunning() }
    }

    @objc private func handleCancel() {
        active = false
        onCancel?()
    }

    public func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject],
                               from connection: AVCaptureConnection) {
        guard active, !didEmit else { return }
        for case let code as AVMetadataMachineReadableCodeObject in metadataObjects {
            guard let value = code.stringValue, value.contains("nnr1:") else { continue }
            didEmit = true
            onScanned?(value)
            return
        }
    }
}
