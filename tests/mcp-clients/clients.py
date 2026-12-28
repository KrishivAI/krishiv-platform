# SPDX-License-Identifier: AGPL-3.0-only
# Copyright 2026 Krishiv AI
"""The LangChain and LlamaIndex MCP clients sign in to a running platform and call a read tool.

Run by `crates/platformd/tests/mcp_serve.rs`, which starts the platform. Given only the MCP address, each client
finds where to sign in, registers itself and asks for authorization; this script then does what a person does on
the console's consent page. Arguments come from the environment: `MCP_URL`, `CONSOLE_URL`, `SESSION_COOKIE`.
"""

import asyncio
import os
import sys
import types
from urllib.parse import parse_qsl, urlsplit

import httpx
from langchain_mcp_adapters.client import MultiServerMCPClient
from mcp.client.auth import OAuthClientProvider, TokenStorage
from mcp.shared.auth import OAuthClientInformationFull, OAuthClientMetadata, OAuthToken

# llama-index-core imports Pillow at load time, and Pillow is left out of this project (pyproject.toml).
# No image is read here, so an empty stand-in is enough.
_pil = types.ModuleType("PIL")
_pil_image = types.ModuleType("PIL.Image")
_pil_image.Image = type("Image", (), {})
_pil.Image = _pil_image
sys.modules.update({"PIL": _pil, "PIL.Image": _pil_image})

from llama_index.tools.mcp import BasicMCPClient, McpToolSpec

MCP_URL = os.environ["MCP_URL"]
CONSOLE_URL = os.environ["CONSOLE_URL"]
SESSION_COOKIE = os.environ["SESSION_COOKIE"]
# Nothing listens here: the script reads the code from the consent answer instead.
REDIRECT = "http://127.0.0.1:50123/callback"
TOOL = "list_computes"


class Memory(TokenStorage):
    """Keeps the client's registration and tokens for this run."""

    def __init__(self) -> None:
        self.tokens: OAuthToken | None = None
        self.client: OAuthClientInformationFull | None = None

    async def get_tokens(self) -> OAuthToken | None:
        return self.tokens

    async def set_tokens(self, tokens: OAuthToken) -> None:
        self.tokens = tokens

    async def get_client_info(self) -> OAuthClientInformationFull | None:
        return self.client

    async def set_client_info(self, client_info: OAuthClientInformationFull) -> None:
        self.client = client_info


class Person:
    """A signed-in person who allows the client."""

    def __init__(self) -> None:
        self.answer: tuple[str, str | None] | None = None

    async def open(self, authorization_url: str) -> None:
        async with httpx.AsyncClient() as browser:
            to_consent = await browser.get(authorization_url)
            assert to_consent.status_code == 303, (
                f"{to_consent.status_code} {to_consent.text}"
            )
            page = urlsplit(to_consent.headers["location"])
            assert page.path == "/authorize", page.path
            consent = await browser.post(
                f"{CONSOLE_URL}/api/v1/me/client-consent",
                headers={
                    "origin": CONSOLE_URL,
                    "cookie": SESSION_COOKIE,
                    "x-krishiv-csrf": "1",
                },
                json={"request": dict(parse_qsl(page.query)), "allow": True},
            )
            assert consent.status_code == 200, f"{consent.status_code} {consent.text}"
        back = dict(parse_qsl(urlsplit(consent.json()["redirect_to"]).query))
        self.answer = (back["code"], back.get("state"))

    async def code(self) -> tuple[str, str | None]:
        assert self.answer is not None, "no authorization was asked for"
        return self.answer


def sign_in(name: str) -> tuple[OAuthClientProvider, Memory]:
    person = Person()
    storage = Memory()
    provider = OAuthClientProvider(
        server_url=MCP_URL,
        client_metadata=OAuthClientMetadata(
            client_name=name,
            redirect_uris=[REDIRECT],
            token_endpoint_auth_method="none",
            grant_types=["authorization_code", "refresh_token"],
            response_types=["code"],
        ),
        storage=storage,
        redirect_handler=person.open,
        callback_handler=person.code,
    )
    return provider, storage


async def langchain() -> None:
    provider, storage = sign_in("LangChain")
    client = MultiServerMCPClient(
        {"krishiv": {"transport": "streamable_http", "url": MCP_URL, "auth": provider}}
    )
    tools = {tool.name: tool for tool in await client.get_tools()}
    answer = str(await tools[TOOL].ainvoke({}))
    assert storage.tokens is not None, "LangChain called a tool without signing in"
    assert "default" in answer, answer
    print(f"LangChain: {TOOL} answered")


async def llama_index() -> None:
    provider, storage = sign_in("LlamaIndex")
    spec = McpToolSpec(BasicMCPClient(MCP_URL, auth=provider))
    tools = {tool.metadata.name: tool for tool in await spec.to_tool_list_async()}
    # LlamaIndex hands a refused call back as a result, not as an exception.
    answer = (await tools[TOOL].acall()).raw_output
    assert storage.tokens is not None, "LlamaIndex called a tool without signing in"
    assert not answer.isError, answer
    assert "default" in str(answer.content), answer
    print(f"LlamaIndex: {TOOL} answered")


async def main() -> None:
    await langchain()
    await llama_index()


asyncio.run(main())
