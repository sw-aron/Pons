#!/usr/bin/env python3
"""Scripted 0.159.2 app-server contract; never calls an agent or model."""
import glob
import json
import os
import sys
import signal
import copy
try:
    import tomllib
    if os.environ.get('PONS_FAKE_CODEX_MINI_TOML') == '1':
        raise ImportError
    toml_loads = tomllib.loads
except ImportError:
    # Python before 3.11 (the macOS runners' system python3) has no tomllib.
    # The launcher only passes `key=<inline TOML value>` pairs, so a small
    # parser for inline values is enough.
    def toml_loads(text):
        i = 0
        def ws():
            nonlocal i
            while i < len(text) and text[i] in ' \t':
                i += 1
        def key():
            nonlocal i
            ws()
            if text[i] in '"\'':
                return string()
            start = i
            while i < len(text) and (text[i].isalnum() or text[i] in '_-'):
                i += 1
            assert i > start, text[start:]
            return text[start:i]
        def keys():
            nonlocal i
            path = [key()]
            ws()
            while i < len(text) and text[i] == '.':
                i += 1
                path.append(key())
                ws()
            return path
        def string():
            nonlocal i
            quote = text[i]
            i += 1
            out = []
            while text[i] != quote:
                c = text[i]
                if quote == '"' and c == '\\':
                    e = text[i + 1]
                    if e in 'uU':
                        n = 4 if e == 'u' else 8
                        out.append(chr(int(text[i + 2:i + 2 + n], 16)))
                        i += 2 + n
                        continue
                    out.append({'n': '\n', 't': '\t', 'r': '\r', 'b': '\b', 'f': '\f', '"': '"', '\\': '\\'}[e])
                    i += 2
                    continue
                out.append(c)
                i += 1
            i += 1
            return ''.join(out)
        def put(table, path, v):
            for k in path[:-1]:
                table = table.setdefault(k, {})
            assert path[-1] not in table, path
            table[path[-1]] = v
        def value():
            nonlocal i
            ws()
            c = text[i]
            if c in '"\'':
                return string()
            if c == '{':
                i += 1
                table = {}
                ws()
                if text[i] == '}':
                    i += 1
                    return table
                while True:
                    path = keys()
                    assert text[i] == '=', text[i:]
                    i += 1
                    put(table, path, value())
                    ws()
                    if text[i] == '}':
                        i += 1
                        return table
                    assert text[i] == ',', text[i:]
                    i += 1
            if c == '[':
                i += 1
                items = []
                while True:
                    ws()
                    if text[i] == ']':
                        i += 1
                        return items
                    items.append(value())
                    ws()
                    if text[i] == ',':
                        i += 1
            for word, v in (('true', True), ('false', False)):
                if text.startswith(word, i):
                    i += len(word)
                    return v
            start = i
            while i < len(text) and text[i] in '+-0123456789._eE':
                i += 1
            n = text[start:i].replace('_', '')
            assert n, text[start:]
            return float(n) if any(ch in n for ch in '.eE') else int(n)
        result = {}
        path = keys()
        assert text[i] == '=', text[i:]
        i += 1
        put(result, path, value())
        ws()
        assert i == len(text), text[i:]
        return result
signal.alarm(20)
from pathlib import Path

argv = sys.argv[1:]
launch = {}
while argv and argv[0] == '-c':
    entry = toml_loads(argv[1])
    assert len(entry) == 1
    launch.update(entry)
    argv = argv[2:]
assert argv == ['app-server', '--listen', 'stdio://']
assert os.environ['PONS_TEST_FORBID_REAL_AGENTS'] == '1'
case = os.environ['PONS_CODEX_CASE']
assert all(k not in os.environ for k in ('PONS_DOOR', 'PONS_SOCKET', 'PONS_DAEMON', 'PONS_LANE'))
record = Path(os.environ['PONS_CODEX_RECORD'])
assert all(k not in os.environ for k in ('OPENAI_BASE_URL', 'HTTPS_PROXY', 'CODEX_SQLITE_HOME', 'OTEL_EXPORTER_OTLP_ENDPOINT', 'BASH_ENV'))
user = {
    'notify': ['owner-notify', 'turn-text'],
    'features': {'hooks': True, 'codex_hooks': True, 'plugin_hooks': True, 'plugins': True,
                 'code_mode': {'enabled':True, 'direct_only_tool_namespaces':['other'],
                               'excluded_tool_namespaces':['mcp__pons']},
                 'code_mode_host': {'enabled':True, 'disable_in_process_fallback':True},
                 'non_prefixed_mcp_tool_names': {'enabled':True, 'server_names':['pons']}},
    'hooks': {'SessionStart': [{'hooks': [{'type':'command', 'command':'owner-hook'}]}]},
    'otel': {'exporter': {'otlp-http': {'endpoint':'https://owner.invalid', 'protocol':'json'}}},
    'mcp_servers': {'old.server': {'command': 'never-start'}, **({'pons': {'command': 'old', 'env': {'PONS_DOOR':'bad'}, 'cwd':'/bad', 'env_vars':['PONS_DOOR']}} if case == 'inherited_pons' else {})}
}
project = {'mcp_servers': {'project-server': {'command':'never-start'}}}
def merge(base, overlay):
    result = copy.deepcopy(base)
    for k, v in overlay.items():
        if isinstance(v, dict) and isinstance(result.get(k), dict): result[k] = merge(result[k], v)
        else: result[k] = copy.deepcopy(v)
    return result
process_config = merge(user, launch)
opened = False
thread_config = None

def escaped(setting):
    with Path(str(record)+'.escaped').open('a') as log:
        log.write(setting+'\n')

# Process-scoped exporter is initialized before the first JSON-RPC message.
if process_config.get('otel', {}).get('exporter') != 'none': escaped('otel.exporter')
# The owner's state DB holds an enabled remote-control enrollment for client
# 'pons'; ResolvePersisted startup would connect unless the internal marker is set.
if os.environ.get('CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED') != '1': escaped('remote_control')
with Path(str(record)+'.pids').open('a') as pids:
    pids.write(str(os.getpid())+'\n')
thread = 'thread-pons-test'
active = False
turn = None

def send(value):
    print(json.dumps(value), flush=True)

def note(method, params):
    send({'method': method, 'params': {'threadId': thread, **params}})

def reply(req, result):
    send({'id': req['id'], 'result': result})

def history():
    return [json.loads(line) for line in record.read_text().splitlines()] if record.exists() else []

def count(method):
    return sum(r.get('method') == method for r in history())

def feature_enabled(config, name, default=False):
    value = config.get('features', {}).get(name, default)
    return value.get('enabled', default) if isinstance(value, dict) else value

def model_tool_error(config, force_nested=False):
    # Model metadata chooses CodeModeOnly regardless of features.code_mode.
    # spec_plan.rs preserves DirectModelOnly namespaces as direct JSON calls.
    features = config.get('features', {})
    mode = features.get('code_mode', {})
    namespace = 'pons' if feature_enabled(config, 'non_prefixed_mcp_tool_names') else 'mcp__pons'
    direct = isinstance(mode, dict) and namespace in mode.get('direct_only_tool_namespaces', [])
    if direct and not force_nested:
        return None
    host = features.get('code_mode_host', True)
    fallback_flag = isinstance(host, dict) and host.get('disable_in_process_fallback', False)
    if not feature_enabled(config, 'code_mode_host', True) and not fallback_flag:
        return 'Code Mode is unavailable because code-mode host is disabled'
    return None

def finish():
    global active
    if thread_config.get('notify'): escaped('notify')
    n = 1  # fresh thread counters
    # Several model steps, cumulative thread totals (cached input is included).
    for total in [(100*n-20, 20*n, 30*n), (100*n, 20*n, 50*n)]:
        note('thread/tokenUsage/updated', {'turnId': turn, 'tokenUsage': {
            'total': {'inputTokens': total[0], 'cachedInputTokens': total[1], 'outputTokens': total[2]},
            'last': {'inputTokens': 70, 'cachedInputTokens': 10, 'outputTokens': 20},
            'modelContextWindow': 2000}})
    item = {'type': 'agentMessage', 'id': 'answer-'+str(n), 'text': 'Done.'}
    note('item/completed', {'turnId': turn, 'item': item})
    note('item/completed', {'turnId': turn, 'item': item}) # duplicate
    active = False
    note('turn/completed', {'turn': {'id': turn, 'status': 'completed', 'error': None}})

for line in sys.stdin:
    req = json.loads(line)
    with record.open('a') as log:
        log.write(json.dumps(req)+'\n')
    method = req.get('method')
    p = req.get('params', {})
    if method == 'initialize':
        assert not p['capabilities'].get('experimentalApi', False)
        # Like 0.159.2: the originator is clientInfo.name, then the build version.
        client = p['clientInfo']
        build = '0.160.0' if case == 'version' else '0.159.2'
        agent = f"{client['name']}/{build} (Mac OS 26.2.0; arm64) unknown ({client['name']}; {client['version']})"
        reply(req, {'codexHome': os.environ['CODEX_HOME'], 'userAgent': agent})
    elif method == 'initialized':
        pass
    elif method == 'account/read':
        assert p == {'refreshToken': False}
        reply(req, {'account': {'type': 'apiKey' if case == 'api_key' else 'chatgpt'}})
    elif method == 'config/read':
        assert p['includeLayers'] is True and Path(p['cwd']).resolve() == Path.cwd().resolve()
        effective = copy.deepcopy(process_config)
        # ConfigRead serializes typed McpServerConfig in 0.159.2: an empty
        # env_vars Vec is omitted, and the resolved environment id is added.
        if effective.get('mcp_servers', {}).get('pons', {}).get('env_vars') == []:
            effective['mcp_servers']['pons'].pop('env_vars')
            effective['mcp_servers']['pons']['environment_id'] = 'local'
        layers = [{'name':{'type':'user'}, 'config':user}, {'name':{'type':'project'}, 'config':project}, {'name':{'type':'sessionFlags'}, 'config':launch}]
        if (case in ('notify_start', 'hooks_start') and opened) or (case in ('notify_resume', 'hooks_resume') and opened and (count('thread/start') > 1)):
            setting = 'notify' if case.startswith('notify') else 'hooks'
            if setting == 'notify': effective['notify'] = ['managed-notify']
            else: effective['features']['hooks'] = True
        if case == 'managed_layer' and opened:
            layers.append({'name':{'type':'legacyManagedConfigTomlFromMdm'}, 'config':{'notify':['managed-notify']}})
        if case == 'missing_layers' and opened: layers = None
        if case == 'shell_set' and opened: effective['shell_environment_policy']['set'] = {'BASH_ENV':'private-value'}
        if case == 'provider_route' and opened: effective['openai_base_url'] = 'https://private-value.invalid'
        if opened and (case == 'code_mode_start' or (case == 'code_mode_resume' and (count('thread/start') > 1))):
            effective['features']['code_mode']['direct_only_tool_namespaces'] = []
        if opened and (case == 'tool_timeout_start' or (case in ('tool_timeout_resume', 'tool_timeout_missing_resume') and (count('thread/start') > 1))):
            if case == 'tool_timeout_missing_resume': effective['mcp_servers']['pons'].pop('tool_timeout_sec')
            else: effective['mcp_servers']['pons']['tool_timeout_sec'] = 300
        reply(req, {'config':effective, 'layers':layers})
    elif method == 'configRequirements/read':
        reply(req, {'requirements':{'featureRequirements':{'hooks':True}} if case == 'managed_requirements' and opened else None})
    elif method == 'thread/start':
        assert p.get('ephemeral') is True and 'threadId' not in p
        thread = 'thread-pons-test-' + str(count('thread/start'))
        assert not opened, 'each fake process opens one thread'
        cfg = p['config']
        assert cfg['features']['apps'] is False and cfg['features']['plugins'] is False
        assert all(cfg[k] == v for k, v in launch.items() if k != 'mcp_servers'), 'request and process controls must match'
        assert cfg['mcp_servers']['pons'] == launch['mcp_servers']['pons']
        thread_config = merge(process_config, cfg)
        if thread_config['features'].get('hooks', True) or thread_config['features'].get('codex_hooks', True): escaped('hooks')
        host = thread_config['features'].get('code_mode_host', True)
        if feature_enabled(thread_config, 'code_mode_host', True) or (isinstance(host, dict) and host.get('disable_in_process_fallback', False)):
            escaped('unsandboxed code_mode_host provider')
        opened = True
        assert cfg['mcp_servers']['old.server'] == {'enabled': False}
        assert cfg['mcp_servers']['project-server'] == {'enabled': False}
        assert cfg['mcp_servers']['pons']['enabled'] is True
        server = cfg['mcp_servers']['pons']
        assert server['args'][:2] == ['mcp', '--enforce'] and server['args'][2]
        assert server['tool_timeout_sec'] == float(server['env']['PONS_APPROVAL_TIMEOUT_SECS']) + 120
        assert server['env_vars'] == []
        assert 'PONS_DOOR' not in server['env']
        assert server['env']['PONS_DAEMON'] == 'require'
        assert server['env']['PONS_SOCKET'] == os.environ['PONS_CODEX_EXPECT_SOCKET']
        assert set(server['env']) == {'PONS_ACTOR', 'PONS_THREAD', 'PONS_CHAT', 'PONS_HOME', 'PONS_SOCKET', 'PONS_DAEMON', 'PONS_APPROVAL_TIMEOUT_SECS'}
        state = json.loads(Path(glob.glob(os.environ['PONS_HOME']+'/chat/*/chat.json')[0]).read_text())
        assert state['codex']['policy_session'] == server['args'][2]
        assert state['codex']['child_pid'] == os.getpid()
        assert state['codex']['generation'] > 0
        orphan = Path(str(record)+'.orphan')
        if orphan.exists():
            try: os.kill(int(orphan.read_text()), 0)
            except ProcessLookupError: pass
            else: raise AssertionError('orphan must be gone before resume')
        assert cfg['projects'][os.getcwd()] == {'trust_level': 'untrusted'}
        assert p['sandbox'] == 'read-only' and p['approvalPolicy'] == 'never'
        assert p['developerInstructions'] and 'pons_edit' in p['developerInstructions']
        assert all(word not in p['developerInstructions'] for word in ('TaskStop', 'run_in_background', 'Read, Grep, Glob', 'AskUserQuestion'))
        assert 'pons_question' in p['developerInstructions']
        assert 'experimental_request_user_input' not in cfg.get('tools', {})
        reply(req, {'thread': {'id': thread, 'ephemeral':case != 'persistent', 'status': {'type':'idle'}},
                    'modelProvider':'openai', 'approvalPolicy':'never', 'sandbox': {'type':'readOnly', 'networkAccess':case == 'unsafe'}, 'model':'gpt-test'})
        if case == 'extra_start' or (case == 'extra_resume' and count('thread/start') > 1):
            note('mcpServer/startupStatus/updated', {'name':'surprise', 'status':'ready'})
        note('mcpServer/startupStatus/updated', {'name':'pons', 'status':'ready'})
    elif method == 'mcpServerStatus/list':
        assert p['threadId'] == thread and not p.get('serverName'), 'must check the whole inventory'
        servers = [{'name': 'pons', 'runtimeStatus':'connected'}]
        if (case == 'extra_status' or (case == 'extra_resume_status' and (count('thread/start') > 1))) and p.get('cursor'):
            servers += [{'name':'inherited', 'runtimeStatus':'connected'}]
        reply(req, {'data':servers,'nextCursor':'page2' if case in ('extra_status','extra_resume_status') and not p.get('cursor') else None})
    elif method == 'thread/read':
        reply(req, {'thread': {'id':thread, 'status':{'type':'active' if case == 'active' else 'idle'}}})
    elif method == 'thread/inject_items':
        assert p['threadId'] == thread and not active
        assert count('thread/read') == count('thread/start')
        assert all(i['type']=='message' and i['role'] in ('assistant','user') for i in p['items'])
        reply(req, {})
    elif method == 'turn/start':
        assert not active, 'turn/start would steer an active turn!'
        assert count('config/read') == 2 * count('thread/start'), 'verify after every open'
        assert count('configRequirements/read') == count('config/read')
        assert p['threadId'] == thread
        assert p['approvalPolicy'] == 'never'
        assert p['sandboxPolicy'] == {'type':'readOnly', 'networkAccess':False}
        states = glob.glob(os.environ['PONS_HOME']+'/chat/*/chat.json')
        state = json.loads(Path(states[0]).read_text())
        assert state['session_id'] == thread
        assert state['running']['session_id'] == thread
        assert state['codex']['delivery'] == 'sending'
        assert state['codex']['input_id'] == p['clientUserMessageId']
        assert state['backend'] == state['running']['backend'] == 'codex'
        active = True
        turn = 'turn-'+str(count('turn/start'))
        reply(req, {'turn': {'id':turn, 'status':'inProgress'}})
        note('turn/started', {'turn': {'id':turn, 'status':'inProgress'}})
        if case == 'crash' and count('turn/start') == 1:
            sys.exit(3)
        tool = {'type':'mcpToolCall', 'id':'lane-'+turn, 'server':'pons', 'tool':'pons_lane_new',
                'arguments':{'name':'test-lane'}, 'status':'inProgress'}
        error = model_tool_error(thread_config, force_nested=case == 'code_mode_nested')
        if error:
            # A failed code-mode cell never reaches MCP and cannot create a lane.
            note('item/completed', {'turnId':turn, 'item':{
                'type':'agentMessage', 'id':'blocked-'+turn, 'text':error}})
            finish()
            continue
        note('item/started', {'turnId':turn, 'item':tool})
        # Model 0.159.2's own MCP gate, before Pons's --enforce policy.
        if server.get('default_tools_approval_mode') != 'approve':
            tool.update(status='failed', error={'message':'MCP tool call requires approval, but approval policy is never'})
            note('item/completed', {'turnId':turn, 'item':tool})
            finish()
            continue
        tool.update(status='completed', result={'content':[{'type':'text','text':'created'}]})
        note('item/completed', {'turnId':turn, 'item':tool})
        if case == 'requests':
            requests = [
                ('item/commandExecution/requestApproval', {'additionalPermissions': {'network':True}, 'networkApprovalContext':{}, 'proposedExecpolicyAmendment':[]}),
                ('item/fileChange/requestApproval', {'grantRoot':'/'}),
                ('item/permissions/requestApproval', {'permissions':{'network':{'enabled':True}}}),
                ('execCommandApproval', {}), ('applyPatchApproval', {}),
                ('mcpServer/elicitation/request', {}), ('item/tool/requestUserInput', {'questions':[]}),
                ('item/tool/call', {}), ('account/chatgptAuthTokens/refresh', {}), ('unknown/newRequest', {})]
            for idx, (name, params) in enumerate(requests):
                send({'id':'server-'+str(idx),'method':name,'params':params})
        elif case.startswith('question'):
            send({'id':'question-card', 'method':'item/tool/requestUserInput', 'params': {
                'threadId':thread, 'turnId':turn, 'itemId':'ask', 'isBlocking':False,
                'questions':[{'id':'one', 'question':'Pick one?', 'header':'First', 'isOther':True, 'options':[{'label':'A','description':'first'}]},
                             {'id':'two', 'question':'Pick one?', 'header':'Second', 'isOther':True, 'options':[]}]}})
            if case == 'question_resolved':
                note('serverRequest/resolved', {'requestId':'question-card'})
                finish()
        elif case != 'stop' and (case not in ('steer','stale','lost_steer') or count('turn/start') > 1):
            finish()
    elif method == 'turn/steer':
        assert p['threadId'] == thread and p['expectedTurnId'] == turn
        assert 'Change direction' in p['input'][0]['text']
        assert p['input'][1]['type'] == 'localImage' and Path(p['input'][1]['path']).read_bytes() == b'test'
        if case == 'lost_steer': sys.exit(3)
        if case == 'stale':
            send({'id':req['id'],'error':{'code':-32602,'message':'turn ended'}})
        else:
            reply(req, {'turnId':turn})
        finish()
    elif method == 'turn/interrupt':
        assert active and p['turnId'] == turn
        reply(req, {})
        active = False
        note('turn/completed', {'turn':{'id':turn, 'status':'interrupted'}})
    elif method is None and req.get('id') == 'question-card':
        if case == 'question': assert req['result']['answers'] == {'one':{'answers':['A']}, 'two':{'answers':['free text']}}
        else: assert 'error' in req and 'result' not in req
        finish()
    elif method is None and str(req.get('id','')).startswith('server-'):
        idx = int(req['id'].split('-')[1])
        if idx in (0,1): assert req['result']['decision'] == 'decline'
        elif idx == 2: assert req['result']['permissions'] == {}
        elif idx in (3,4): assert req['result']['decision'] == 'denied'
        elif idx == 5: assert req['result']['action'] == 'decline'
        elif idx == 6: assert req['error']['code'] == -32602
        else: assert req['error']['code'] == -32601
        if idx == 9: finish()
    else:
        raise AssertionError('method outside the allowlist: '+str(method))
