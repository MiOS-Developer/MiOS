# AI-hint: Hermetic regressions for the model router: a client disconnect cancels upstream inference and upstream ownership is kept.
# AI-related: usr/libexec/mios/mios-model-router
"""ASGI disconnect and upstream-ownership regressions; no live model requests."""
import asyncio
import importlib.machinery
import importlib.util
import json
from pathlib import Path
import types
import unittest
from unittest.mock import Mock, patch

import httpx
from starlette.requests import Request

ROOT=Path(__file__).resolve().parents[1]
def load_router(source=None):
    path=ROOT/'usr/libexec/mios/mios-model-router'
    loader=importlib.machinery.SourceFileLoader('router_disconnect_test',str(path))
    spec=importlib.util.spec_from_loader(loader.name,loader)
    module=importlib.util.module_from_spec(spec)
    with patch('subprocess.run',return_value=types.SimpleNamespace(stdout='')):
        if source is None:loader.exec_module(module)
        else:exec(compile(source,str(path),'exec'),module.__dict__)
    return module

class Body(httpx.AsyncByteStream):
    def __init__(self,hold=False):
        self.started=asyncio.Event();self.release=asyncio.Event();self.closes=0;self.cancelled=0
        if not hold:self.release.set()
    async def __aiter__(self):
        self.started.set()
        try:
            await self.release.wait()
            yield b'{"choices":[{"message":{"content":"fixture"}}]}'
        except asyncio.CancelledError:
            self.cancelled+=1;raise
    async def aclose(self):self.closes+=1

class Client:
    def __init__(self,responses,hold_headers=False):
        self.responses=list(responses);self.requests=[];self.started=asyncio.Event();self.release=asyncio.Event();self.cancelled=0
        if not hold_headers:self.release.set()
    def build_request(self,*args,**kwargs):return httpx.Request(*args,**kwargs)
    async def send(self,request,stream=False):
        self.requests.append(request);self.started.set()
        try:await self.release.wait()
        except asyncio.CancelledError:self.cancelled+=1;raise
        response=self.responses.pop(0)
        if isinstance(response,Exception):raise response
        return response
    # Baseline negative control uses the original buffered convenience method.
    async def post(self,url,**kwargs):
        response=await self.send(self.build_request('POST',url,**kwargs),stream=True)
        try:await response.aread();return response
        finally:await response.aclose()

class RouterDisconnect(unittest.IsolatedAsyncioTestCase):
    source_override=None
    async def asyncSetUp(self):
        self.router=load_router(self.source_override)
        self.router._candidates=lambda _: [{'name':'one','base':'http://fixture-one/v1','model':'fixture-one'}, {'name':'two','base':'http://fixture-two/v1','model':'fixture-two'}]
        self.router._cool=Mock()
        self.queue=asyncio.Queue()
        self.scope={'type':'http','method':'POST','path':'/v1/chat/completions','headers':[], 'client':('127.0.0.1',54321),'asgi':{'spec_version':'2.3'}}
    def request(self,stream=False):
        self.payload={'model':'logical','stream':stream,'tools':[{'type':'function','function':{'name':'read_fixture','parameters':{'type':'object','properties':{}}}}],'messages':[{'role':'user','content':'fixture'}]}
        self.queue.put_nowait({'type':'http.request','body':json.dumps(self.payload).encode(),'more_body':False})
        return Request(self.scope,self.queue.get)
    def client(self,bodies,statuses=None,hold_headers=False):
        responses=[httpx.Response(status,stream=body) for status,body in zip(statuses or [200]*len(bodies),bodies)]
        self.router._client=Client(responses,hold_headers=hold_headers)
        return self.router._client
    async def done(self,task):
        try:return await asyncio.wait_for(task,0.8)
        except TimeoutError:self.fail('Disconnected handler kept upstream inference running')
    async def asyncTearDown(self):
        await asyncio.sleep(0)
        leaked=[task for task in asyncio.all_tasks() if task.get_name().startswith('mios-router-') and not task.done()]
        self.assertEqual(leaked,[])
    async def test_completed_response_preserves_tools_and_headers(self):
        body=Body();client=self.client([body]);response=await self.router._passthrough('/chat/completions',self.request())
        self.assertEqual(response.status_code,200);self.assertEqual(response.headers['x-mios-lane'],'one')
        self.assertEqual(json.loads(client.requests[0].content),{**self.payload,'model':'fixture-one'})
        self.assertEqual(body.closes,1);self.router._cool.assert_not_called()
    async def test_live_caller_backend_failure_still_falls_back(self):
        first,second=Body(),Body();client=self.client([first,second],[502,200])
        response=await self.router._passthrough('/chat/completions',self.request())
        self.assertEqual(response.headers['x-mios-lane'],'two');self.assertEqual(len(client.requests),2)
        self.assertEqual((first.closes,second.closes),(1,1));self.router._cool.assert_called_once_with('one')
    async def test_disconnect_cancels_buffered_read_without_failover(self):
        body=Body(hold=True);client=self.client([body,Body()])
        task=asyncio.create_task(self.router._passthrough('/chat/completions',self.request()))
        await body.started.wait();self.queue.put_nowait({'type':'http.disconnect'})
        response=await self.done(task)
        self.assertEqual(response.status_code,499);self.assertEqual(len(client.requests),1)
        self.assertEqual((body.cancelled,body.closes),(1,1));self.router._cool.assert_not_called()
    async def test_already_disconnected_caller_starts_no_upstream(self):
        client=self.client([Body()]);request=self.request();self.queue.put_nowait({'type':'http.disconnect'})
        response=await self.router._passthrough('/chat/completions',request)
        self.assertEqual(response.status_code,499);self.assertEqual(client.requests,[])
    async def test_disconnect_during_stream_headers_cancels_request(self):
        client=self.client([Body()],hold_headers=True)
        task=asyncio.create_task(self.router._passthrough('/chat/completions',self.request(stream=True)))
        await client.started.wait();self.queue.put_nowait({'type':'http.disconnect'})
        response=await self.done(task)
        self.assertEqual(response.status_code,499);self.assertEqual(client.cancelled,1)
        self.assertEqual(len(client.requests),1);self.router._cool.assert_not_called()
    async def test_handler_cancellation_cleans_buffered_read(self):
        body=Body(hold=True);client=self.client([body,Body()])
        task=asyncio.create_task(self.router._passthrough('/chat/completions',self.request()))
        await body.started.wait();task.cancel()
        with self.assertRaises(asyncio.CancelledError):await task
        self.assertEqual((body.cancelled,body.closes),(1,1));self.assertEqual(len(client.requests),1);self.router._cool.assert_not_called()
    async def test_handler_cancellation_cleans_stream_headers(self):
        client=self.client([Body()],hold_headers=True)
        task=asyncio.create_task(self.router._passthrough('/chat/completions',self.request(stream=True)))
        await client.started.wait();task.cancel()
        with self.assertRaises(asyncio.CancelledError):await task
        self.assertEqual(client.cancelled,1);self.assertEqual(len(client.requests),1);self.router._cool.assert_not_called()
    async def test_stream_disconnect_closes_upstream_body(self):
        body=Body(hold=True);self.client([body]);response=await self.router._passthrough('/chat/completions',self.request(stream=True))
        async def send(_):pass
        task=asyncio.create_task(response(self.scope,self.queue.get,send))
        await body.started.wait();self.queue.put_nowait({'type':'http.disconnect'});await self.done(task)
        self.assertEqual(body.closes,1);self.router._cool.assert_not_called()
    async def test_disconnect_before_stream_body_still_closes_upstream(self):
        body=Body();self.client([body]);response=await self.router._passthrough('/chat/completions',self.request(stream=True));headers=asyncio.Event()
        async def send(message):
            if message['type']=='http.response.start':headers.set();await asyncio.Event().wait()
        task=asyncio.create_task(response(self.scope,self.queue.get,send))
        await headers.wait();self.queue.put_nowait({'type':'http.disconnect'});await self.done(task)
        self.assertFalse(body.started.is_set());self.assertEqual(body.closes,1)
    async def test_simultaneous_disconnect_and_backend_failure_has_no_fallback(self):
        client=self.client([],hold_headers=True);client.responses=[httpx.ReadError('fixture failure'),httpx.Response(200,stream=Body())]
        task=asyncio.create_task(self.router._passthrough('/chat/completions',self.request()))
        await client.started.wait();self.queue.put_nowait({'type':'http.disconnect'});client.release.set()
        response=await self.done(task)
        self.assertEqual(response.status_code,499);self.assertEqual(len(client.requests),1);self.router._cool.assert_not_called()

if __name__=='__main__':unittest.main(verbosity=2)
