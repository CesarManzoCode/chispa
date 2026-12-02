# url-shortener

`POST` con `{"url"}` guarda un código en Postgres y responde 201 `{"code"}`; `GET /<proyecto>/s/<código>`, por ruta propia, responde 302 a la URL guardada; un código desconocido responde 404.

```sh
psql "$DATABASE_URL" -f examples/url-shortener/schema.sql
chispa secrets set --admin http://127.0.0.1:9701 --project demo "DATABASE_URL=$DATABASE_URL"
chispa deploy --admin http://127.0.0.1:9701 --project demo --function shortener examples/url-shortener
curl -X PUT http://127.0.0.1:9701/_chispa/v1/projects/demo/routes \
  -d '{"routes": [{"pattern": "/s/:code", "function": "shortener"}]}'

curl -s http://127.0.0.1:9700/demo/shortener -d '{"url": "https://example.com/docs"}'
curl -i http://127.0.0.1:9700/demo/s/<código>
```

`DATABASE_URL` es la cadena de conexión de tokio-postgres (por ejemplo `host=/ruta/al/socket port=5432 user=chispa dbname=postgres`).
