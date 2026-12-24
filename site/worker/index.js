// The site is static assets. The only thing code does here: www.example.com sends people to the
// apex (the canonical address in every page's <head>), keeping the path and query.
export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.hostname === "www.example.com") {
      url.hostname = "example.com";
      return Response.redirect(url.toString(), 301);
    }
    return env.ASSETS.fetch(request);
  },
};
