import AppKit
import Foundation
import SwiftUI
import VelaHostCore

// MARK: - Observable State & Read-Only Guide Canvas

@MainActor
final class VelaGuideOverlayModel: ObservableObject {
    @Published var annotations: [VelaGuideAnnotation] = []
    @Published var annotationDisplayBoundsCG: CGRect = .zero
}

struct VelaGuideScreenCanvasView: View {
    @ObservedObject var model: VelaGuideOverlayModel
    let displayID: CGDirectDisplayID
    /// Quartz global origin & size of this specific `NSScreen`.
    let screenOriginCG: CGPoint
    let screenSize: CGSize

    private static let auroraCyan = Color(hex: 0x2AD1E3)
    private static let oceanBlue = Color(hex: 0x38BDF8)

    var body: some View {
        let screenRectCG = CGRect(origin: screenOriginCG, size: screenSize)
        ZStack(alignment: .topLeading) {
            Color.clear
            if !model.annotations.isEmpty && model.annotationDisplayBoundsCG.intersects(screenRectCG) {
                guideAnnotationsLayer
            }
        }
        .frame(width: screenSize.width, height: screenSize.height)
    }

    private var guideAnnotationsLayer: some View {
        Canvas { ctx, _ in
            let boundsCG = model.annotationDisplayBoundsCG
            guard boundsCG.width > 1, boundsCG.height > 1 else { return }
            let offsetX = boundsCG.origin.x - screenOriginCG.x
            let offsetY = boundsCG.origin.y - screenOriginCG.y

            for ann in model.annotations {
                let x = offsetX + (CGFloat(min(ann.x1000, 1000)) / 1000.0) * boundsCG.width
                let y = offsetY + (CGFloat(min(ann.y1000, 1000)) / 1000.0) * boundsCG.height
                let w = (CGFloat(min(ann.w1000, 1000)) / 1000.0) * boundsCG.width
                let h = (CGFloat(min(ann.h1000, 1000)) / 1000.0) * boundsCG.height

                switch ann.kind {
                case .highlight:
                    let rect = CGRect(x: x, y: y, width: max(24, w), height: max(24, h))
                    let shape = Path(roundedRect: rect, cornerRadius: 10, style: .continuous)
                    ctx.fill(shape, with: .color(Self.auroraCyan.opacity(0.10)))
                    ctx.stroke(shape, with: .color(Self.auroraCyan.opacity(0.95)), lineWidth: 2.5)
                    if !ann.label.isEmpty {
                        drawCanvasPill(&ctx, label: ann.label, anchor: CGPoint(x: x, y: max(12, y - 32)))
                    }
                case .circle:
                    let radius: CGFloat = w > 12 ? (w * 0.5) : 28
                    let rect = CGRect(x: x - radius, y: y - radius, width: radius * 2, height: radius * 2)
                    let ring = Path(ellipseIn: rect)
                    ctx.fill(ring, with: .color(Self.auroraCyan.opacity(0.10)))
                    ctx.stroke(ring, with: .color(Self.auroraCyan.opacity(0.95)), lineWidth: 3.0)
                    let outer = Path(ellipseIn: rect.insetBy(dx: -6, dy: -6))
                    ctx.stroke(outer, with: .color(Self.oceanBlue.opacity(0.45)), lineWidth: 1.5)
                    if !ann.label.isEmpty {
                        drawCanvasPill(&ctx, label: ann.label, anchor: CGPoint(x: x + radius + 10, y: max(12, y - 14)))
                    }
                case .arrow:
                    let endX = w > 0 ? (offsetX + (CGFloat(min(ann.w1000, 1000)) / 1000.0) * boundsCG.width) : min(screenSize.width - 20, x + 70)
                    let endY = h > 0 ? (offsetY + (CGFloat(min(ann.h1000, 1000)) / 1000.0) * boundsCG.height) : max(20, y - 50)
                    var shaft = Path()
                    shaft.move(to: CGPoint(x: endX, y: endY))
                    shaft.addLine(to: CGPoint(x: x, y: y))
                    ctx.stroke(shaft, with: .color(Self.auroraCyan.opacity(0.95)), style: StrokeStyle(lineWidth: 3.0, lineCap: .round))
                    let angle = atan2(y - endY, x - endX)
                    let headLen: CGFloat = 14
                    var head = Path()
                    head.move(to: CGPoint(x: x, y: y))
                    head.addLine(to: CGPoint(x: x - headLen * cos(angle - .pi / 6), y: y - headLen * sin(angle - .pi / 6)))
                    head.move(to: CGPoint(x: x, y: y))
                    head.addLine(to: CGPoint(x: x - headLen * cos(angle + .pi / 6), y: y - headLen * sin(angle + .pi / 6)))
                    ctx.stroke(head, with: .color(Self.auroraCyan.opacity(0.95)), style: StrokeStyle(lineWidth: 3.0, lineCap: .round))
                    if !ann.label.isEmpty {
                        drawCanvasPill(&ctx, label: ann.label, anchor: CGPoint(x: endX + 8, y: max(12, endY - 14)))
                    }
                case .label:
                    let text = ann.label.isEmpty ? "Vela Guide" : ann.label
                    drawCanvasPill(&ctx, label: text, anchor: CGPoint(x: x, y: y))
                }
            }
        }
        .allowsHitTesting(false)
    }

    private func drawCanvasPill(_ ctx: inout GraphicsContext, label: String, anchor: CGPoint) {
        let resolved = ctx.resolve(
            Text(label)
                .font(.system(size: 13, weight: .semibold))
                .foregroundColor(.white)
        )
        let measured = resolved.measure(in: CGSize(width: 260, height: 60))
        let padX: CGFloat = 10
        let padY: CGFloat = 5
        let w = measured.width + padX * 2
        let h = measured.height + padY * 2
        let clampedX = max(8, min(screenSize.width - w - 8, anchor.x))
        let clampedY = max(8, min(screenSize.height - h - 8, anchor.y))
        let box = CGRect(x: clampedX, y: clampedY, width: w, height: h)
        let bg = Path(roundedRect: box, cornerRadius: h * 0.5, style: .continuous)
        ctx.fill(bg, with: .color(Color(red: 0.05, green: 0.08, blue: 0.12, opacity: 0.88)))
        ctx.stroke(bg, with: .color(Self.auroraCyan.opacity(0.92)), lineWidth: 1.4)
        ctx.draw(resolved, in: box.insetBy(dx: padX, dy: padY))
    }
}

// MARK: - Multi-Screen Click-Through Guide Controller

private final class PassthroughHostingView<Content: View>: NSHostingView<Content> {
    override func hitTest(_ point: NSPoint) -> NSView? {
        nil
    }
}

private final class GuideOverlayPanel: NSPanel {
    let displayID: CGDirectDisplayID
    let screenBoundsCG: CGRect

    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
    override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect {
        frameRect
    }

    init(screen: NSScreen, displayID: CGDirectDisplayID, screenBoundsCG: CGRect, model: VelaGuideOverlayModel) {
        self.displayID = displayID
        self.screenBoundsCG = screenBoundsCG
        let localRect = NSRect(origin: .zero, size: screen.frame.size)

        super.init(
            contentRect: screen.frame,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        level = .screenSaver
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        ignoresMouseEvents = true
        isReleasedWhenClosed = false
        hidesOnDeactivate = false
        sharingType = .none
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle, .stationary]
        setFrame(screen.frame, display: false)

        let root = VelaGuideScreenCanvasView(
            model: model,
            displayID: displayID,
            screenOriginCG: screenBoundsCG.origin,
            screenSize: screenBoundsCG.size
        )
        let hosting = PassthroughHostingView(rootView: root)
        hosting.frame = localRect
        hosting.autoresizingMask = [.width, .height]
        contentView = hosting
    }
}

/// Multi-screen click-through read-only AI visual guidance overlay (`GuideOverlay`).
/// Zero idle CPU/GPU tax: panels exist only while annotations are actively displayed.
@MainActor
final class VelaGuideOverlayController {
    static let shared = VelaGuideOverlayController()

    private let model = VelaGuideOverlayModel()
    private var panels: [GuideOverlayPanel] = []
    private var screenObserver: NSObjectProtocol?
    private var annotationsDismissWorkItem: DispatchWorkItem?

    private init() {}

    func apply(annotations: [VelaGuideAnnotation], clear: Bool, displayBoundsCG: CGRect) {
        annotationsDismissWorkItem?.cancel()
        annotationsDismissWorkItem = nil

        if clear && annotations.isEmpty {
            model.annotations = []
            model.annotationDisplayBoundsCG = .zero
            teardown()
            return
        }
        guard !annotations.isEmpty, displayBoundsCG.width > 1, displayBoundsCG.height > 1 else {
            model.annotations = []
            model.annotationDisplayBoundsCG = .zero
            teardown()
            return
        }

        ensurePanelsAcrossScreens()
        model.annotationDisplayBoundsCG = displayBoundsCG
        model.annotations = annotations

        let maxTtlMs = annotations.map { $0.ttlMs == 0 ? UInt32(4500) : $0.ttlMs }.max() ?? 4500
        let clampedSec = max(0.5, min(30.0, Double(maxTtlMs) / 1000.0))
        let work = DispatchWorkItem { [weak self] in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.model.annotations = []
                self.model.annotationDisplayBoundsCG = .zero
                self.teardown()
            }
        }
        annotationsDismissWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + clampedSec, execute: work)
    }

    func teardown() {
        annotationsDismissWorkItem?.cancel()
        annotationsDismissWorkItem = nil
        if let obs = screenObserver {
            NotificationCenter.default.removeObserver(obs)
            screenObserver = nil
        }
        model.annotations = []
        model.annotationDisplayBoundsCG = .zero
        for p in panels {
            p.orderOut(nil)
        }
        panels.removeAll()
        CapturePipeline.setExcludedHudWindowIDs([], forGroup: "guide")
    }

    private func ensurePanelsAcrossScreens() {
        if panels.isEmpty {
            rebuildPanels()
        } else {
            for p in panels {
                p.sharingType = .none
                p.orderFrontRegardless()
            }
        }
        if screenObserver == nil {
            screenObserver = NotificationCenter.default.addObserver(
                forName: NSApplication.didChangeScreenParametersNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.rebuildPanels()
                }
            }
        }
    }

    private func rebuildPanels() {
        for p in panels {
            p.orderOut(nil)
        }
        panels = NSScreen.screens.map { screen in
            let id = (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
                ?? CGMainDisplayID()
            let boundsCG = CGDisplayBounds(id)
            let panel = GuideOverlayPanel(
                screen: screen,
                displayID: id,
                screenBoundsCG: boundsCG,
                model: model
            )
            panel.orderFrontRegardless()
            return panel
        }
        let windowIDs = Set(panels.compactMap { $0.windowNumber > 0 ? CGWindowID($0.windowNumber) : nil })
        CapturePipeline.setExcludedHudWindowIDs(windowIDs, forGroup: "guide")
    }
}
