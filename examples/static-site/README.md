# static-site

Sirve `index.html`, `style.css` y `404.html` con su `Content-Type`, un `ETag` fuerte y 304 cuando `If-None-Match` lo trae. La función importa los archivos con `import ... with { type: "text" }`.

```sh
chispa deploy --admin http://127.0.0.1:9701 --project demo --function site examples/static-site

curl -i http://127.0.0.1:9700/demo/site/
curl -i http://127.0.0.1:9700/demo/site/style.css
curl -i http://127.0.0.1:9700/demo/site/no-existe
```

Abre el sitio con la barra final (`/demo/site/`) para que `style.css` se resuelva dentro de la función.
