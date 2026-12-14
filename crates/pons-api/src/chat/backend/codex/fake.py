#!/usr/bin/env python3
"""Scripted 0.159.2 app-server contract; never calls an agent or model."""
import glob
import json
import os
import sys
import signal
signal.alarm(20)
from pathlib import Path

assert sys.argv[1:] == ['app-server', '--listen', 'stdio://']
assert os.environ['PONS_TEST_FORBID_REAL_AGENTS'] == '1'
case = os.environ['PONS_CODEX_CASE']
assert all(k not in os.environ for k in ('PONS_DOOR', 'PONS_SOCKET', 'PONS_DAEMON', 'PONS_LANE'))
record = Path(os.environ['PONS_CODEX_RECORD'])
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

def finish():
    global active
    n = count('turn/start')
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
        reply(req, {'config': {'mcp_servers': {'old.server': {'command': 'never-start'}, **({'pons': {'command': 'old', 'env': {'PONS_DOOR':'bad'}, 'cwd':'/bad', 'env_vars':['PONS_DOOR']}} if case == 'inherited_pons' else {})}},
                    'layers': [{'config': {'mcp_servers': {'project-server': {'command':'never-start'}}}}]})
    elif method in ('thread/start', 'thread/resume'):
        assert count('config/read') == count('thread/start') + count('thread/resume')
        cfg = p['config']
        assert cfg['features'] == {'apps': False, 'plugins': False}
        assert cfg['mcp_servers']['old.server'] == {'enabled': False}
        assert cfg['mcp_servers']['project-server'] == {'enabled': False}
        assert cfg['mcp_servers']['pons']['enabled'] is True
        server = cfg['mcp_servers']['pons']
        assert server['args'][:2] == ['mcp', '--enforce'] and server['args'][2]
        assert server['env_vars'] == []
        assert 'PONS_DOOR' not in server['env']
        assert server['env']['PONS_DAEMON'] == 'require'
        assert server['env']['PONS_SOCKET'] == os.environ['PONS_CODEX_EXPECT_SOCKET']
        assert set(server['env']) == {'PONS_ACTOR', 'PONS_THREAD', 'PONS_CHAT', 'PONS_HOME', 'PONS_SOCKET', 'PONS_DAEMON'}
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
        assert p['developerInstructions'] and 'Delegate all writes' in p['developerInstructions']
        assert all(word not in p['developerInstructions'] for word in ('TaskStop', 'run_in_background', 'Read, Grep, Glob', 'AskUserQuestion'))
        assert 'Ask the person in prose' in p['developerInstructions']
        assert 'experimental_request_user_input' not in cfg.get('tools', {})
        if method == 'thread/resume':
            assert p['threadId'] == thread
        reply(req, {'thread': {'id': thread, 'status': {'type':'idle'}},
                    'modelProvider':'openai', 'approvalPolicy':'never', 'sandbox': {'type':'readOnly', 'networkAccess':case == 'unsafe'}, 'model':'gpt-test'})
        if case == 'extra_start' or (case == 'extra_resume' and method == 'thread/resume'):
            note('mcpServer/startupStatus/updated', {'name':'surprise', 'status':'ready'})
        note('mcpServer/startupStatus/updated', {'name':'pons', 'status':'ready'})
    elif method == 'mcpServerStatus/list':
        assert p['threadId'] == thread and not p.get('serverName'), 'must check the whole inventory'
        servers = [{'name': 'pons', 'runtimeStatus':'connected'}]
        if (case == 'extra_status' or (case == 'extra_resume_status' and count('thread/resume'))) and p.get('cursor'):
            servers += [{'name':'inherited', 'runtimeStatus':'connected'}]
        reply(req, {'data':servers,'nextCursor':'page2' if case in ('extra_status','extra_resume_status') and not p.get('cursor') else None})
    elif method == 'thread/read':
        reply(req, {'thread': {'id':thread, 'status':{'type':'active' if case == 'active' else 'idle'}}})
    elif method == 'turn/start':
        assert not active, 'turn/start would steer an active turn!'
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
        elif case != 'stop':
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
