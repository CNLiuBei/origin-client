import SwiftUI

extension View {
    /// 正在显示连接失败时，网络恢复、回到前台或重新进入这个页面就再请求一次。
    func reloadWhenConnectionReturns(failed: Bool, action: @escaping () async -> Void) -> some View {
        modifier(ReloadWhenConnectionReturns(failed: failed, action: action))
    }
}

private struct ReloadWhenConnectionReturns: ViewModifier {
    var failed: Bool
    var action: () async -> Void
    @Environment(\.scenePhase) private var scenePhase

    func body(content: Content) -> some View {
        content
            .onChange(of: scenePhase) { _, phase in
                guard failed, phase == .active else { return }
                Task { await action() }
            }
            .onAppear {
                guard failed else { return }
                Task { await action() }
            }
            .onReceive(NotificationCenter.default.publisher(for: .originConnectionRecovered)) { _ in
                guard failed else { return }
                Task { await action() }
            }
    }
}

/// 连不上服务器时的整页提示。标题说发生了什么，说明告诉人影片还在、下一步做什么，原始原因放在次要位置。
struct ServerUnreachableView: View {
    var detail: String
    var serverNames: [String] = []
    var retry: () -> Void

    var body: some View {
        let copy = Copy(detail: detail, serverNames: serverNames)
        VStack(spacing: 22) {
            Image(systemName: copy.symbol)
                .font(.system(size: 28, weight: .medium))
                .foregroundStyle(.secondary)
                .frame(width: 72, height: 72)
                .glassEffect(.regular, in: .circle)
                .accessibilityHidden(true)

            VStack(spacing: 8) {
                Text(copy.title)
                    .font(.title2.weight(.semibold))
                    .multilineTextAlignment(.center)
                Text(copy.message)
                    .font(.body)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if copy.showsDetail {
                Text(detail)
                    .font(.footnote)
                    .foregroundStyle(.tertiary)
                    .multilineTextAlignment(.center)
                    .lineLimit(3)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(.fill.tertiary, in: .rect(cornerRadius: 10))
            }

            VStack(spacing: 10) {
                Button(action: retry) {
                    Label("再试一次", systemImage: "arrow.clockwise")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.glassProminent)
                .controlSize(.large)

                NavigationLink(value: Route.servers) {
                    Label("检查服务器", systemImage: "server.rack")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.glass)
                .controlSize(.large)
            }
        }
        .padding(.horizontal, 28)
        .frame(maxWidth: 360)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityElement(children: .contain)
    }

    private struct Copy {
        var symbol: String
        var title: String
        var message: String
        var showsDetail: Bool

        init(detail: String, serverNames: [String]) {
            let subject = Self.subject(serverNames)
            let kind = Kind(detail)
            symbol = kind.symbol
            title = kind.title
            message = kind.message(subject)
            let trimmed = detail.trimmingCharacters(in: .whitespacesAndNewlines)
            showsDetail = !trimmed.isEmpty && trimmed != message && trimmed != title
        }

        private static func subject(_ names: [String]) -> String {
            let unique = names.filter { !$0.isEmpty }
            switch unique.count {
            case 0: return "服务器"
            case 1: return "「\(unique[0])」"
            case 2: return "「\(unique[0])」和「\(unique[1])」"
            default: return "这几台服务器"
            }
        }

        private enum Kind {
            case offlineNetwork
            case timeout
            case certificate
            case signedOut
            case unreachable

            init(_ detail: String) {
                if detail.contains("网络未连接") {
                    self = .offlineNetwork
                } else if detail.contains("超时") {
                    self = .timeout
                } else if detail.contains("证书") || detail.contains("HTTPS") {
                    self = .certificate
                } else if detail.contains("认证") || detail.contains("密码") || detail.contains("Token") || detail.contains("登录") {
                    self = .signedOut
                } else {
                    self = .unreachable
                }
            }

            var symbol: String {
                switch self {
                case .offlineNetwork: "wifi.slash"
                case .timeout: "clock.badge.exclamationmark"
                case .certificate: "lock.shield"
                case .signedOut: "person.crop.circle.badge.exclamationmark"
                case .unreachable: "wifi.exclamationmark"
                }
            }

            var title: String {
                switch self {
                case .offlineNetwork: "网络未连接"
                case .timeout: "服务器没有回应"
                case .certificate: "安全连接被拒绝"
                case .signedOut: "登录已失效"
                case .unreachable: "暂时连不上"
                }
            }

            func message(_ subject: String) -> String {
                switch self {
                case .offlineNetwork:
                    return "这台设备现在上不了网。连上之后，再试一次。"
                case .timeout:
                    return "\(subject)没有在时间内应答。它可能暂时不在线，或地址和端口不对。"
                case .certificate:
                    return "\(subject)的证书不受信任。可以改用 HTTP，或在服务器设置里允许自签名证书。"
                case .signedOut:
                    return "保存在这台设备上的登录状态不能再用了。到服务器页重新登录。"
                case .unreachable:
                    return "\(subject)现在没有回应。影片还在服务器上，没有丢。"
                }
            }
        }
    }
}
