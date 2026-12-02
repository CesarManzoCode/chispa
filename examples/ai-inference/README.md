# ai-inference

`POST` con `{"prompt"}` llama a un llama-server local (`/v1/chat/completions`, `temperature: 0`, `seed: 42`, `max_tokens: 16`) y responde `{"completion","completion_tokens"}`.

```sh
scripts/fetch-deps.sh
llama-server -m .cache/deps/SmolLM2-135M-Instruct-Q8_0.gguf --host 127.0.0.1 --port 8080 -c 512 -t 2 &

chispa secrets set --admin http://127.0.0.1:9701 --project demo AI_URL=http://127.0.0.1:8080
chispa deploy --admin http://127.0.0.1:9701 --project demo --function ai examples/ai-inference

curl -s http://127.0.0.1:9700/demo/ai -d '{"prompt": "Say hello."}'
```

El `egress` de `function.json` permite `127.0.0.1:8080`; si llama-server escucha en otro puerto, cámbialo ahí.
