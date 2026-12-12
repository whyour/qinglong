import { Spin } from 'antd';
import './loading.less';

const NewPageLoading = () => (
  <div className="panel-page-loading">
    <Spin size="large" />
  </div>
);

export default NewPageLoading;
