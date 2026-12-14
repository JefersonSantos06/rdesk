import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge_for_generated.dart' show Int64List;

import 'i18n.dart';
import 'rust/api/agents.dart' as agents;

/// Settings → AI agents: the agent keys (made, listed, revoked) with which `rdesk mcp` lets
/// an AI agent act on chosen computers. A key is shown once; the server keeps only its hash.
class AgentKeysPage extends StatefulWidget {
  const AgentKeysPage({super.key});

  @override
  State<AgentKeysPage> createState() => _AgentKeysPageState();
}

class _AgentKeysPageState extends State<AgentKeysPage> {
  agents.AgentKeys? _data;
  String? _error;
  bool _loading = true;

  /// The key just made: shown only now.
  String? _created;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    setState(() => _loading = true);
    try {
      final d = await agents.agentKeys();
      if (!mounted) return;
      setState(() {
        _data = d;
        _error = null;
        _loading = false;
      });
    } catch (e) {
      if (!mounted) return;
      setState(() {
        _error = e.toString();
        _loading = false;
      });
    }
  }

  Future<void> _new() async {
    final d = _data;
    if (d == null) return;
    final key = await Navigator.of(context).push<String>(
      MaterialPageRoute(builder: (_) => _NewKeyPage(computers: d.computers)),
    );
    if (key == null || !mounted) return;
    setState(() => _created = key);
    _load();
  }

  Future<void> _revoke(agents.AgentKeyInfo k) async {
    final ok = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(t('Revoke the agent key ${k.name}?', 'Revogar a chave de agente ${k.name}?')),
        content: Text(t('Agents using it lose access at once, and their sessions end.',
            'Os agentes que a usam perdem o acesso na hora, e as sessões deles terminam.')),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx, false), child: Text(t('Cancel', 'Cancelar'))),
          FilledButton(
            style: FilledButton.styleFrom(backgroundColor: Theme.of(ctx).colorScheme.error),
            onPressed: () => Navigator.pop(ctx, true),
            child: Text(t('Revoke', 'Revogar')),
          ),
        ],
      ),
    );
    if (ok != true || !mounted) return;
    final messenger = ScaffoldMessenger.of(context);
    try {
      await agents.revokeAgentKey(id: k.id);
      messenger.showSnackBar(SnackBar(content: Text(t('${k.name} was revoked.', '${k.name} foi revogada.'))));
    } catch (e) {
      messenger.showSnackBar(SnackBar(content: Text(e.toString())));
    }
    _load();
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final d = _data;
    return Scaffold(
      appBar: AppBar(title: Text(t('AI agents', 'Agentes de IA'))),
      floatingActionButton: d == null
          ? null
          : FloatingActionButton.extended(
              onPressed: _new,
              icon: const Icon(Icons.add),
              label: Text(t('New key', 'Nova chave')),
            ),
      body: RefreshIndicator(
        onRefresh: _load,
        child: ListView(padding: const EdgeInsets.only(bottom: 96), children: [
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 12, 16, 8),
            child: Text(
              t(
                'With an agent key, an AI agent (Claude Code and the like, through `rdesk mcp` on a computer) acts on the computers the key names, as an agent of yours. Each computer must also allow AI agents: in its Manage access (long-press it in the list) and on the computer itself (This computer → Security).',
                'Com uma chave de agente, um agente de IA (Claude Code e afins, pelo `rdesk mcp` num computador) age nos computadores que a chave nomeia, como um agente seu. Cada computador também precisa permitir agentes de IA: em Gerenciar acesso (toque e segure nele na lista) e no próprio computador (Este computador → Segurança).',
              ),
              style: theme.textTheme.bodySmall,
            ),
          ),
          if (_created != null) _CreatedCard(keyText: _created!, onDismiss: () => setState(() => _created = null)),
          if (_loading && d == null)
            const Padding(padding: EdgeInsets.all(48), child: Center(child: CircularProgressIndicator())),
          if (_error != null)
            ListTile(
              leading: Icon(Icons.error_outline, color: theme.colorScheme.error),
              title: Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
              trailing: TextButton(onPressed: _load, child: Text(t('Try again', 'Tentar de novo'))),
            ),
          if (d != null && d.keys.isEmpty)
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
              child: Text(t('No keys yet.', 'Nenhuma chave ainda.')),
            ),
          if (d != null)
            for (final k in d.keys) _KeyTile(info: k, onRevoke: () => _revoke(k)),
        ]),
      ),
    );
  }
}

class _KeyTile extends StatelessWidget {
  const _KeyTile({required this.info, required this.onRevoke});
  final agents.AgentKeyInfo info;
  final VoidCallback onRevoke;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final k = info;
    final used = k.lastUsed == null ? t('never used', 'nunca usada') : t('used ${ago(k.lastUsed!)}', 'usada ${ago(k.lastUsed!)}');
    final String state;
    if (k.revoked) {
      state = t('revoked', 'revogada');
    } else if (!k.live) {
      state = t('expired', 'expirada');
    } else {
      state = t('${k.daysLeft} day(s) left', '${k.daysLeft} dia(s) restante(s)');
    }
    return ListTile(
      leading: Icon(Icons.key, color: k.live ? theme.colorScheme.primary : theme.colorScheme.outline),
      title: Text(k.name),
      subtitle: Text('${k.prefix}… · ${k.computers.join(', ')}\n$state · $used'),
      isThreeLine: true,
      trailing: k.live
          ? IconButton(tooltip: t('Revoke', 'Revogar'), icon: const Icon(Icons.block), onPressed: onRevoke)
          : null,
    );
  }
}

/// The key just made, with how to give it to an agent: shown only now.
class _CreatedCard extends StatelessWidget {
  const _CreatedCard({required this.keyText, required this.onDismiss});
  final String keyText;
  final VoidCallback onDismiss;

  void _copy(BuildContext context, String text, String done) {
    Clipboard.setData(ClipboardData(text: text));
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(done)));
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final setup = agents.agentKeySetup(key: keyText);
    final mono = theme.textTheme.bodySmall?.copyWith(fontFamily: 'monospace');
    return Card(
      margin: const EdgeInsets.fromLTRB(16, 8, 16, 8),
      color: theme.colorScheme.secondaryContainer,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(16, 12, 8, 12),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Row(children: [
            Icon(Icons.check_circle_outline, color: theme.colorScheme.primary),
            const SizedBox(width: 8),
            Expanded(
              child: Text(t('New agent key (shown only now, copy it):', 'Nova chave de agente (mostrada só agora, copie-a):'),
                  style: theme.textTheme.titleSmall),
            ),
            IconButton(tooltip: t('Close', 'Fechar'), icon: const Icon(Icons.close), onPressed: onDismiss),
          ]),
          Row(children: [
            Expanded(child: SelectableText(keyText, style: mono)),
            IconButton(
              tooltip: t('Copy', 'Copiar'),
              icon: const Icon(Icons.copy),
              onPressed: () => _copy(context, keyText, t('Key copied.', 'Chave copiada.')),
            ),
          ]),
          const SizedBox(height: 8),
          Text(
            t('Keep it like a password: whoever has it acts as an agent of yours. In Claude Code, on a computer with rdesk:',
                'Guarde-a como uma senha: quem a tiver age como um agente seu. No Claude Code, num computador com o rdesk:'),
            style: theme.textTheme.bodySmall,
          ),
          Row(children: [
            Expanded(child: SelectableText(setup, style: mono)),
            IconButton(
              tooltip: t('Copy', 'Copiar'),
              icon: const Icon(Icons.copy),
              onPressed: () => _copy(context, setup, t('Command copied.', 'Comando copiado.')),
            ),
          ]),
        ]),
      ),
    );
  }
}

/// The new-key form; pops with the key's text once made.
class _NewKeyPage extends StatefulWidget {
  const _NewKeyPage({required this.computers});
  final List<agents.AgentKeyComputer> computers;

  @override
  State<_NewKeyPage> createState() => _NewKeyPageState();
}

class _NewKeyPageState extends State<_NewKeyPage> {
  final _name = TextEditingController();
  final _chosen = <int>{};
  int _days = 30;
  bool _busy = false;
  String? _error;

  late final List<int> _dayChoices = {1, 7, 30, 90, 180, agents.agentKeyMaxDays()}
      .where((d) => d <= agents.agentKeyMaxDays())
      .toList()
    ..sort();

  @override
  void dispose() {
    _name.dispose();
    super.dispose();
  }

  Future<void> _create() async {
    setState(() {
      _busy = true;
      _error = null;
    });
    try {
      final key = await agents.createAgentKey(
        name: _name.text,
        machineIds: Int64List.fromList(_chosen.toList()),
        days: _days,
      );
      if (mounted) Navigator.pop(context, key);
    } catch (e) {
      if (mounted) {
        setState(() {
          _error = e.toString();
          _busy = false;
        });
      }
    }
  }

  String _daysLabel(int d) => d == 1 ? t('1 day', '1 dia') : t('$d days', '$d dias');

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final ok = !_busy && _name.text.trim().isNotEmpty && _chosen.isNotEmpty;
    return Scaffold(
      appBar: AppBar(title: Text(t('New agent key', 'Nova chave de agente'))),
      body: ListView(padding: const EdgeInsets.only(bottom: 24), children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
          child: TextField(
            controller: _name,
            autofocus: true,
            onChanged: (_) => setState(() {}),
            decoration: InputDecoration(
              labelText: t('Name', 'Nome'),
              hintText: t('e.g. Claude Code tests', 'ex.: testes do Claude Code'),
              helperText: t('Shown at the computer and in the logs', 'Aparece no computador e nos registros'),
            ),
          ),
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 16, 16, 0),
          child: DropdownButtonFormField<int>(
            initialValue: _days,
            decoration: InputDecoration(labelText: t('Valid for', 'Válida por')),
            items: [for (final d in _dayChoices) DropdownMenuItem(value: d, child: Text(_daysLabel(d)))],
            onChanged: (v) => setState(() => _days = v ?? _days),
          ),
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 20, 16, 4),
          child: Text(t('Computers it may reach', 'Computadores que ela pode acessar'),
              style: theme.textTheme.labelLarge?.copyWith(color: theme.colorScheme.primary)),
        ),
        if (widget.computers.isEmpty)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
            child: Text(t('You reach no computer yet.', 'Você ainda não acessa nenhum computador.')),
          ),
        for (final c in widget.computers)
          CheckboxListTile(
            value: _chosen.contains(c.machineId),
            title: Text(c.name),
            subtitle: Text(switch (c.agents) {
              'on' => t('agents on', 'agentes ligados'),
              'refused' => t('refused by the computer', 'recusado pelo computador'),
              _ => t('agents off', 'agentes desligados'),
            }),
            onChanged: _busy
                ? null
                : (on) => setState(() {
                      if (on == true) {
                        _chosen.add(c.machineId);
                      } else {
                        _chosen.remove(c.machineId);
                      }
                    }),
          ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 8, 16, 0),
          child: Text(
            t(
              'Each computer must also allow AI agents: in its Manage access (on the server) and on the computer itself (This computer → Security).',
              'Cada computador também precisa permitir agentes de IA: em Gerenciar acesso (no servidor) e no próprio computador (Este computador → Segurança).',
            ),
            style: theme.textTheme.bodySmall,
          ),
        ),
        if (_error != null)
          Padding(
            padding: const EdgeInsets.fromLTRB(16, 12, 16, 0),
            child: Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
          ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 20, 16, 0),
          child: FilledButton.icon(
            onPressed: ok ? _create : null,
            icon: _busy
                ? const SizedBox(width: 18, height: 18, child: CircularProgressIndicator(strokeWidth: 2))
                : const Icon(Icons.key),
            label: Text(t('Create key', 'Criar chave')),
          ),
        ),
      ]),
    );
  }
}
