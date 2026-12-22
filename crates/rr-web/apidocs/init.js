// Swagger UI for the OpenAPI listener. The document comes from this
// listener, requests go to it as well (same origin); nothing is loaded from
// other sites, so this works without internet access.
window.ui = SwaggerUIBundle({
  url: 'openapi.json',
  dom_id: '#swagger-ui',
  deepLinking: true,
  // The default would send the document to validator.swagger.io.
  validatorUrl: null,
  tryItOutEnabled: false,
  persistAuthorization: false,
  // State-changing requests with the session cookie need the CSRF token.
  requestInterceptor: (req) => {
    const csrf = sessionStorage.getItem('rr-csrf');
    if (csrf && !/^(GET|HEAD|OPTIONS)$/i.test(req.method || 'GET')) req.headers['X-CSRF-Token'] = csrf;
    return req;
  },
  responseInterceptor: (res) => {
    if (res.url && res.url.endsWith('/api/v1/auth/login') && res.ok && res.obj && res.obj.csrf) sessionStorage.setItem('rr-csrf', res.obj.csrf);
    return res;
  },
});
