import 'package:material_ui/material_ui.dart';

import 'i18n.dart';
import 'rust/api/agents.dart' as agents;
import 'rust/api/app.dart' as api;

/// Manage access → AI agents (MCP) for a computer one manages: off by default; on, the
/// access profile agent keys get there.
class AgentAccessPage extends StatefulWidget {
  const AgentAccessPage({super.key, required this.computer});
  final api.Computer computer;

  @override
  State<AgentAccessPage> createState() => _AgentAccessPageState();
}

class _AgentAccessPageState extends State<AgentAccessPage> {
  agents.AgentAccess? _access;

  /// The profile chosen here (0: agents off), saved with Save.
  int _profile = 0;
  String? _error;
  bool _saving = false;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final a = await agents.agentAccess(machineId: widget.computer.machineId);
      if (!mounted) return;
      setState(() {
        _access = a;
        _profile = a.profile;
        _error = null;
      });
    } catch (e) {
      if (mounted) setState(() => _error = e.toString());
    }
  }

  Future<void> _save() async {
    setState(() {
      _saving = true;
      _error = null;
    });
    final messenger = ScaffoldMessenger.of(context);
    try {
      await agents.setAgentProfile(machineId: widget.computer.machineId, profile: _profile);
      if (!mounted) return;
      messenger.showSnackBar(SnackBar(
          content: Text(_profile == 0
              ? t('AI agents are off on ${widget.computer.name}.', 'Agentes de IA desligados em ${widget.computer.name}.')
              : t('AI agents are allowed on ${widget.computer.name}.', 'Agentes de IA permitidos em ${widget.computer.name}.'))));
      Navigator.pop(context);
    } catch (e) {
      if (mounted) {
        setState(() {
          _error = e.toString();
          _saving = false;
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final a = _access;
    final on = _profile != 0;
    final changed = a != null && _profile != a.profile;
    return Scaffold(
      appBar: AppBar(
        title: Text(t('AI agents (MCP)', 'Agentes de IA (MCP)')),
        actions: [
          TextButton(
            onPressed: changed && !_saving ? _save : null,
            child: Text(t('Save', 'Salvar')),
          ),
        ],
      ),
      body: ListView(padding: const EdgeInsets.only(bottom: 24), children: [
        ListTile(
          title: Text(widget.computer.name, style: theme.textTheme.titleMedium),
          subtitle: Text('${widget.computer.os} · ${widget.computer.owner}'),
        ),
        if (_saving) const LinearProgressIndicator(),
        if (_error != null)
          ListTile(
            leading: Icon(Icons.error_outline, color: theme.colorScheme.error),
            title: Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
            trailing: a == null ? TextButton(onPressed: _load, child: Text(t('Try again', 'Tentar de novo'))) : null,
          ),
        if (a == null && _error == null)
          const Padding(padding: EdgeInsets.all(48), child: Center(child: CircularProgressIndicator())),
        if (a != null) ...[
          SwitchListTile(
            secondary: const Icon(Icons.smart_toy_outlined),
            title: Text(t('Allow AI agents (MCP)', 'Permitir agentes de IA (MCP)')),
            value: on,
            // Least privilege first: the terminal only, until someone chooses more.
            onChanged: _saving ? null : (v) => setState(() => _profile = v ? a.defaultProfile : 0),
          ),
          if (!on)
            _Note(t('Off: no AI agent reaches this computer, whatever agent keys say.',
                'Desligado: nenhum agente de IA acessa este computador, digam o que disserem as chaves de agente.')),
          if (on) ...[
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 12, 16, 4),
              child: Text(t('Agents get', 'Agentes recebem'),
                  style: theme.textTheme.labelLarge?.copyWith(color: theme.colorScheme.primary)),
            ),
            RadioGroup<int>(
              groupValue: _profile,
              onChanged: (v) {
                if (!_saving && v != null) setState(() => _profile = v);
              },
              child: Column(children: [
                for (final p in a.profiles) RadioListTile<int>(value: p.id, title: Text(p.name)),
                if (!a.profiles.any((p) => p.id == _profile))
                  RadioListTile<int>(value: _profile, title: Text(t('(profile removed)', '(perfil removido)'))),
              ]),
            ),
            _Note(t(
              'An agent key made by someone who may reach it gets this here, never more than that person has, and never the clipboard, sound, restart, lock or an administrator terminal. Each session and action is logged, and shown at the computer.',
              'Uma chave de agente criada por quem pode acessá-lo recebe isto aqui, nunca mais do que essa pessoa tem, e nunca a área de transferência, o som, reiniciar, bloquear ou um terminal de administrador. Cada sessão e ação fica registrada, e aparece no computador.',
            )),
            if (!a.agentsKnown)
              _Warning(t('Its rdesk does not know AI agents yet (it refuses them): update it.',
                  'O rdesk dele ainda não conhece agentes de IA (ele os recusa): atualize-o.'))
            else if (a.computerAllows == null)
              _Warning(t('The computer itself refuses agents now: allow them on it, in This computer → Security.',
                  'O próprio computador recusa agentes agora: permita-os nele, em Este computador → Segurança.'))
            else
              _Note(t('Its own setting lets agents do at most: ${a.computerAllows}.',
                  'A configuração dele deixa agentes fazerem no máximo: ${a.computerAllows}.')),
          ],
        ],
      ]),
    );
  }
}

/// A computer's recent sessions (for who manages it), agents' sessions marked as theirs.
class HistoryPage extends StatefulWidget {
  const HistoryPage({super.key, required this.computer});
  final api.Computer computer;

  @override
  State<HistoryPage> createState() => _HistoryPageState();
}

class _HistoryPageState extends State<HistoryPage> {
  List<agents.HistoryItem>? _list;
  String? _error;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final l = await agents.computerHistory(machineId: widget.computer.machineId);
      if (mounted) {
        setState(() {
          _list = l;
          _error = null;
        });
      }
    } catch (e) {
      if (mounted) setState(() => _error = e.toString());
    }
  }

  String _duration(agents.HistoryItem e) {
    final end = e.endedAt;
    if (end == null) return t('still connected', 'ainda conectado');
    final m = (((end - e.startedAt) < 0 ? 0 : end - e.startedAt) + 59) ~/ 60;
    return '$m min';
  }

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final l = _list;
    return Scaffold(
      appBar: AppBar(title: Text(t('History · ${widget.computer.name}', 'Histórico · ${widget.computer.name}'))),
      body: RefreshIndicator(
        onRefresh: _load,
        child: ListView(children: [
          if (_error != null)
            ListTile(
              leading: Icon(Icons.error_outline, color: theme.colorScheme.error),
              title: Text(_error!, style: TextStyle(color: theme.colorScheme.error)),
            ),
          if (l == null && _error == null)
            const Padding(padding: EdgeInsets.all(48), child: Center(child: CircularProgressIndicator())),
          if (l != null && l.isEmpty)
            Padding(
              padding: const EdgeInsets.all(16),
              child: Text(t('No sessions yet.', 'Nenhuma sessão ainda.')),
            ),
          if (l != null)
            for (final e in l)
              ListTile(
                leading: Icon(e.isAgent ? Icons.smart_toy_outlined : Icons.person_outline,
                    color: e.isAgent ? theme.colorScheme.tertiary : null),
                title: Text(e.who),
                subtitle: Text(e.detail),
                trailing: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  crossAxisAlignment: CrossAxisAlignment.end,
                  children: [
                    Text(ago(e.startedAt), style: theme.textTheme.bodySmall),
                    Text(_duration(e),
                        style: theme.textTheme.bodySmall?.copyWith(color: theme.colorScheme.onSurfaceVariant)),
                  ],
                ),
              ),
        ]),
      ),
    );
  }
}

class _Note extends StatelessWidget {
  const _Note(this.text);
  final String text;

  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(16, 4, 16, 8),
        child: Text(text, style: Theme.of(context).textTheme.bodySmall),
      );
}

class _Warning extends StatelessWidget {
  const _Warning(this.text);
  final String text;

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return ListTile(
      leading: Icon(Icons.warning_amber, color: c.tertiary),
      title: Text(text, style: Theme.of(context).textTheme.bodyMedium),
    );
  }
}
