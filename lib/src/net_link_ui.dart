import 'package:flutter/material.dart';

import 'rust/api.dart';

class NetHostConfig {
  const NetHostConfig({
    required this.bindAddr,
    required this.roomCode,
    required this.strictRomMatch,
  });

  final String bindAddr;
  final String roomCode;
  final bool strictRomMatch;
}

class NetJoinConfig {
  const NetJoinConfig({required this.targetAddr, required this.roomCode});

  final String targetAddr;
  final String roomCode;
}

class NetLinkBar extends StatelessWidget {
  const NetLinkBar({
    super.key,
    required this.isWeb,
    required this.hasRom,
    required this.status,
    required this.onStartHost,
    required this.onStartJoin,
    required this.onConfirmPeer,
    required this.onStopLink,
  });

  final bool isWeb;
  final bool hasRom;
  final NetLinkStatus status;
  final VoidCallback onStartHost;
  final VoidCallback onStartJoin;
  final ValueChanged<bool> onConfirmPeer;
  final VoidCallback onStopLink;

  @override
  Widget build(BuildContext context) {
    final isConnected = status.kind == NetLinkStatusKind.connected;
    final isAwaiting =
        status.kind == NetLinkStatusKind.awaitingPeerConfirmation;
    final isFailed = status.kind == NetLinkStatusKind.failed;

    final (title, subtitle) = _describeStatus();

    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      decoration: BoxDecoration(
        color: isConnected
            ? const Color(0xFFDBEAF0)
            : isFailed
            ? const Color(0xFFF3DFDF)
            : isAwaiting
            ? const Color(0xFFF3EBD3)
            : const Color(0xFFE7EDE0),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(
          color: isConnected
              ? const Color(0xFF427A8E)
              : isFailed
              ? const Color(0xFFB35353)
              : isAwaiting
              ? const Color(0xFFA6863C)
              : const Color(0xFFB7C5A4),
        ),
      ),
      child: Wrap(
        spacing: 12,
        runSpacing: 8,
        crossAxisAlignment: WrapCrossAlignment.center,
        alignment: WrapAlignment.spaceBetween,
        children: [
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                isConnected
                    ? Icons.link
                    : isFailed
                    ? Icons.link_off
                    : Icons.lan_outlined,
                color: const Color(0xFF1D402A),
              ),
              const SizedBox(width: 10),
              Flexible(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      title,
                      style: const TextStyle(
                        fontWeight: FontWeight.w700,
                        color: Color(0xFF1D402A),
                      ),
                    ),
                    Text(
                      subtitle,
                      style: const TextStyle(
                        fontSize: 12,
                        color: Color(0xFF3E523F),
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
          if (!isWeb && hasRom) _buildActions(),
        ],
      ),
    );
  }

  (String, String) _describeStatus() {
    if (isWeb) {
      return ('NET 雙人連線（Web 不支援）', '瀏覽器沙盒無法開啟原生 TCP 連線，請使用桌面版或行動版');
    }
    if (!hasRom) {
      return ('NET 雙人連線：待命', '請先載入 .gb / .gbc ROM（例如 DrMario.gb）即可開房或加入');
    }

    return switch (status.kind) {
      NetLinkStatusKind.disconnected => (
        'NET 雙人連線：未連線',
        '含四層 Handshake 驗證（協定魔數 / GameBoy 硬體 / ROM / 房間碼）',
      ),
      NetLinkStatusKind.hosting => (
        '等待玩家加入：${status.bindAddr ?? ''}',
        '房間配對碼：${status.roomCode ?? ''}（同機雙開請連 127.0.0.1:埠號）',
      ),
      NetLinkStatusKind.connecting => (
        '正在連線至 ${status.targetAddr ?? ''}...',
        '進行四層協定交握驗證中',
      ),
      NetLinkStatusKind.awaitingPeerConfirmation => (
        '跨版本連線請求：${status.peerRomTitle ?? '未知遊戲'}',
        '模式：${status.peerMode ?? ''}，與本機 ROM 不同，是否允許建立虛擬 Link Cable？',
      ),
      NetLinkStatusKind.connected => (
        '已連線：${status.peerRomTitle ?? 'Game Boy'}',
        '對方模式：${status.peerMode ?? ''}・往返延遲 ${status.rttMs} ms',
      ),
      NetLinkStatusKind.failed => (
        'NET 連線失敗／中斷',
        status.errorMessage ?? '未知網路錯誤',
      ),
    };
  }

  Widget _buildActions() {
    return switch (status.kind) {
      NetLinkStatusKind.disconnected || NetLinkStatusKind.failed => Wrap(
        spacing: 8,
        runSpacing: 6,
        children: [
          FilledButton.tonalIcon(
            onPressed: onStartHost,
            icon: const Icon(Icons.wifi_tethering, size: 18),
            label: const Text('開房 Host'),
          ),
          OutlinedButton.icon(
            onPressed: onStartJoin,
            icon: const Icon(Icons.login, size: 18),
            label: const Text('加入 Join'),
          ),
        ],
      ),
      NetLinkStatusKind.hosting || NetLinkStatusKind.connecting =>
        OutlinedButton(onPressed: onStopLink, child: const Text('取消連線')),
      NetLinkStatusKind.awaitingPeerConfirmation => Wrap(
        spacing: 8,
        runSpacing: 6,
        children: [
          FilledButton(
            onPressed: () => onConfirmPeer(true),
            child: const Text('允許連線'),
          ),
          OutlinedButton(
            onPressed: () => onConfirmPeer(false),
            child: const Text('拒絕'),
          ),
        ],
      ),
      NetLinkStatusKind.connected => OutlinedButton(
        onPressed: onStopLink,
        child: const Text('斷開連線'),
      ),
    };
  }
}

Future<NetHostConfig?> showNetHostDialog(BuildContext context) {
  return showDialog<NetHostConfig>(
    context: context,
    builder: (context) => const _NetHostDialog(),
  );
}

Future<NetJoinConfig?> showNetJoinDialog(BuildContext context) {
  return showDialog<NetJoinConfig>(
    context: context,
    builder: (context) => const _NetJoinDialog(),
  );
}

class _NetHostDialog extends StatefulWidget {
  const _NetHostDialog();

  @override
  State<_NetHostDialog> createState() => _NetHostDialogState();
}

class _NetHostDialogState extends State<_NetHostDialog> {
  final TextEditingController _bindController = TextEditingController(
    text: '0.0.0.0:17474',
  );
  final TextEditingController _roomController = TextEditingController(
    text: '1234',
  );
  bool _strictRomMatch = false;

  @override
  void dispose() {
    _bindController.dispose();
    _roomController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('建立 NET 雙人房間 (Host)'),
      content: SizedBox(
        width: 400,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            TextField(
              controller: _bindController,
              decoration: const InputDecoration(
                labelText: '監聽位址與埠號',
                helperText: '同機雙開測試請在 Join 端輸入 127.0.0.1:17474',
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _roomController,
              decoration: const InputDecoration(
                labelText: '房間配對碼 (Room Token)',
              ),
            ),
            const SizedBox(height: 12),
            SwitchListTile(
              contentPadding: EdgeInsets.zero,
              title: const Text('嚴格要求完全相同的 ROM 檔'),
              subtitle: const Text('關閉時若對方為跨版本遊戲，會跳出確認提示'),
              value: _strictRomMatch,
              onChanged: (value) => setState(() => _strictRomMatch = value),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          onPressed: () {
            final bindAddr = _bindController.text.trim();
            final roomCode = _roomController.text.trim();
            if (bindAddr.isEmpty) {
              return;
            }
            Navigator.of(context).pop(
              NetHostConfig(
                bindAddr: bindAddr,
                roomCode: roomCode,
                strictRomMatch: _strictRomMatch,
              ),
            );
          },
          child: const Text('開始監聽'),
        ),
      ],
    );
  }
}

class _NetJoinDialog extends StatefulWidget {
  const _NetJoinDialog();

  @override
  State<_NetJoinDialog> createState() => _NetJoinDialogState();
}

class _NetJoinDialogState extends State<_NetJoinDialog> {
  final TextEditingController _targetController = TextEditingController(
    text: '127.0.0.1:17474',
  );
  final TextEditingController _roomController = TextEditingController(
    text: '1234',
  );

  @override
  void dispose() {
    _targetController.dispose();
    _roomController.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      title: const Text('加入 NET 雙人房間 (Join)'),
      content: SizedBox(
        width: 400,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            TextField(
              controller: _targetController,
              decoration: const InputDecoration(
                labelText: '主機 IP 與埠號',
                helperText: '例如 127.0.0.1:17474 或區網 IP:17474',
              ),
            ),
            const SizedBox(height: 12),
            TextField(
              controller: _roomController,
              decoration: const InputDecoration(
                labelText: '房間配對碼 (Room Token)',
              ),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('取消'),
        ),
        FilledButton(
          onPressed: () {
            final targetAddr = _targetController.text.trim();
            final roomCode = _roomController.text.trim();
            if (targetAddr.isEmpty) {
              return;
            }
            Navigator.of(
              context,
            ).pop(NetJoinConfig(targetAddr: targetAddr, roomCode: roomCode));
          },
          child: const Text('連線'),
        ),
      ],
    );
  }
}
