# krishiv-platform (Python)

The Python SDK of the Krishiv Data Platform API. **In development; not yet released.**

```python
from krishiv_platform import Client

client = Client("https://platform.example.com", token="...")
for compute in client.paginate("list_computes", path={"ws": "default"}):
    print(compute["name"], compute["state"])

# Needs an install with the enterprise features: without them a second workspace answers 409.
started = client.request("create_workspace", body={"name": "analytics"})
client.wait(started.body)
```

A table load is long work of a workspace, and a pipeline update has its own wait:

```python
load = client.request("load_table", path={"ws": ws}, body=request)
client.wait(load.body, workspace=ws)

update = client.request("run_pipeline", path={"ws": ws, "pipeline": pipeline}, body={})
client.wait_for_pipeline_update(update.body, workspace=ws, pipeline=pipeline)
```

The models are in `krishiv_platform.models`.

`_generated.py` (models and the table of operations) is written from `openapi.json` by `cargo xtask sdks`;
everything else is written by hand. Tests: `PYTHONPATH=src python3 -m unittest discover -s tests`.
