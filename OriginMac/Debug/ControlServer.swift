#if DEBUG
import AppKit
import Network
import SwiftUI

/// 仅 Debug 构建启用的本机控制接口（只监听 127.0.0.1），供 AI / 脚本驱动应用、读取状态，
/// 无需每一步都截图。端口默认 8765，可用环境变量 ORIGIN_CONTROL_PORT 修改。
/// 接口列表见 `GET /help`，命令行封装见 scripts/originctl。
final class ControlServer {
    static let shared = ControlServer()

    private var listener: NWListener?
    private var handler: ControlHandler?
    /// 由主窗口注入 SwiftUI 的 openSettings；窗口出现前退回到菜单动作
    var openSettings: () -> Void = { NSApp.sendAction(Selector(("showSettingsWindow:")), to: nil, from: nil) }

    func start(app: AppModel, navigation: MacNavigation) {
        guard listener == nil else { return }
        handler = ControlHandler(app: app, navigation: navigation, openSettings: { [unowned self] in openSettings() })
        let port = ProcessInfo.processInfo.environment["ORIGIN_CONTROL_PORT"].flatMap(UInt16.init) ?? 8765
        let parameters = NWParameters.tcp
        parameters.allowLocalEndpointReuse = true
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!)
        guard let listener = try? NWListener(using: parameters) else {
            NSLog("[ControlServer] 无法监听端口 \(port)")
            return
        }
        listener.newConnectionHandler = { [weak self] connection in
            MainActor.assumeIsolated { self?.accept(connection) }
        }
        listener.stateUpdateHandler = { state in
            NSLog("[ControlServer] 监听状态 %@", "\(state)")
            if case .ready = state { NSLog("[ControlServer] 已启动：http://127.0.0.1:\(port)/help") }
            if case let .failed(error) = state { NSLog("[ControlServer] 启动失败：\(error)") }
        }
        listener.start(queue: .main)
        self.listener = listener
    }

    private func accept(_ connection: NWConnection) {
        connection.start(queue: .main)
        // 慢速或不完整的本机请求不能一直占用连接。
        Task {
            try? await Task.sleep(for: .seconds(15))
            connection.cancel()
        }
        receive(connection, buffer: Data())
    }

    private func receive(_ connection: NWConnection, buffer: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 20) { [weak self] data, _, isComplete, error in
            MainActor.assumeIsolated {
                var buffer = buffer
                if let data { buffer.append(data) }
                do {
                    if let request = try ControlRequest(buffer) {
                        Task {
                            let response = await self?.handler?.handle(request) ?? .error("服务未就绪", status: 503)
                            connection.send(content: response.encoded, completion: .contentProcessed { _ in connection.cancel() })
                        }
                    } else if isComplete || error != nil {
                        connection.cancel()
                    } else {
                        self?.receive(connection, buffer: buffer)
                    }
                } catch {
                    let status = (error as? ControlRequestError) == .forbidden ? 403 : 400
                    connection.send(content: ControlResponse.error("无效或不允许的请求", status: status).encoded,
                                    completion: .contentProcessed { _ in connection.cancel() })
                }
            }
        }
    }
}

#endif
